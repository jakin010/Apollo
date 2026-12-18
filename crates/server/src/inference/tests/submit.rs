use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::{Input, Url};
use apollo_engine::{Run, Submission};
use apollo_proto::legacy::Task;
use apollo_proto::legacy::classify_chunk::Payload;
use apollo_proto::legacy::inference_server::Inference;
use tokio::sync::oneshot;
use tonic::{Request, Response, Status};

use crate::auth::AuthInterceptor;
use crate::ext::{OVERLOADED_HEADER, StatusExt};
use crate::inference::inference_service::InferenceService;
use crate::serve::serve_with_shutdown;
use crate::testing::{
    NSFW, as_caller, blake3_hex, classify_data, fixture, fixture_with, served, stored_task,
    stream_of, uploads,
};

#[tokio::test]
async fn bad_requests_are_rejected_and_leave_no_upload() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    let code = |r: Result<Response<Task>, Status>| r.unwrap_err().code();

    // No such model: refused before the inline content is staged.
    let err = code(
        svc.classify(Request::new(classify_data(&["nope"], "")))
            .await,
    );
    assert_eq!(err, tonic::Code::InvalidArgument);
    assert_eq!(uploads(&f.engine), 0);

    let mut no_media = classify_data(&["m"], "");
    no_media.input = None;
    let mut no_run = classify_data(&["m"], "");
    no_run.run = None;
    let mut long_wait = classify_data(&["m"], "");
    long_wait.wait_seconds = 301;
    let mut big_metadata = classify_data(&["m"], "");
    big_metadata.metadata = (0..17).map(|i| (format!("k{i}"), String::new())).collect();
    for req in [no_media, no_run, long_wait, big_metadata] {
        assert_eq!(
            code(svc.classify(Request::new(req)).await),
            tonic::Code::InvalidArgument
        );
    }
    assert_eq!(uploads(&f.engine), 0);
}

/// Over `[app].max_memory` (any process is over 1kb), so every submission
/// is refused as overloaded.
const OVER_MEMORY: &str = r#"
    [app]
    max_memory = "1kb"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
"#;

#[tokio::test]
async fn an_overloaded_instance_refuses_inline_content_before_staging_it() {
    let f = fixture_with(OVER_MEMORY).await;
    let svc = InferenceService::new(f.engine.clone());
    let status = svc
        .classify(Request::new(classify_data(&["nsfw"], "")))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::ResourceExhausted);
    assert_eq!(
        status.metadata().get(OVERLOADED_HEADER).unwrap(),
        "memory",
        "{status:?}"
    );
    assert_eq!(uploads(&f.engine), 0, "nothing was written to disk");
}

#[tokio::test]
async fn refusals_tell_a_proxy_whether_another_instance_may_take_them() {
    let f = fixture_with(OVER_MEMORY).await;
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(serve_with_shutdown(
        f.engine.clone(),
        addr,
        async {
            let _ = stopped.await;
        },
        AuthInterceptor::disabled(),
        None,
    ));
    let mut client = loop {
        match apollo_proto::legacy::inference_client::InferenceClient::connect(format!(
            "http://{addr}"
        ))
        .await
        {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };

    // Overloaded: tagged with the reason, so it may go to another instance.
    let status = client
        .classify(classify_data(&["nsfw"], ""))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::ResourceExhausted);
    assert_eq!(status.metadata().get(OVERLOADED_HEADER).unwrap(), "memory");
    assert!(status.metadata().get("grpc-retry-pushback-ms").is_none());

    // Too large: every instance would refuse it, so no tag and no retries.
    let big = Status::too_large("content exceeds the 1-byte limit".into());
    assert_eq!(big.code(), tonic::Code::ResourceExhausted);
    assert_eq!(big.metadata().get("grpc-retry-pushback-ms").unwrap(), "-1");
    assert!(big.metadata().get(OVERLOADED_HEADER).is_none());
    let _ = stop.send(());
}

#[tokio::test]
async fn a_repeat_during_the_first_store_gets_the_task_not_a_refusal() {
    // One nsfw input at a time, so the first submission's reservation fills
    // the model's limit while its task is being stored.
    let dir = tempfile::tempdir().unwrap();
    let mut config: Config =
        "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\nmax_pending = 1\n"
            .parse::<Config>()
            .unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        sqlite: Some(SqliteConfig {
            path: dir.path().join("t.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let (held, release) = apollo_engine::testing::HeldCreate::new(storage.clone(), false);
    let engine =
        apollo_engine::testing::offline_engine(Arc::new(config), Arc::new(held), None).unwrap();
    let svc = InferenceService::new(engine.clone());

    // The first caller gives up while its task is being stored.
    let first = Submission {
        input: Input::Image(Url {
            main: "file:///nonexistent/apollo-test.png".into(),
            fallback: None,
        }),
        run: Run::Models(vec!["nsfw".into()]),
        metadata: Default::default(),
        request_id: Some("r".into()),
        content_hash: None,
    };
    let gave_up =
        tokio::time::timeout(Duration::from_millis(100), engine.submit(first, None)).await;
    assert!(gave_up.is_err());

    // Its repeat, with inline content, waits for that store instead of
    // being refused by the first one's reservation.
    let repeat = tokio::spawn(async move {
        svc.classify(Request::new(classify_data(&["nsfw"], "r")))
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!repeat.is_finished());
    release.add_permits(1);
    let task = tokio::time::timeout(Duration::from_secs(10), repeat)
        .await
        .expect("the repeat finished")
        .unwrap()
        .expect("the first task, not RESOURCE_EXHAUSTED")
        .into_inner();
    let stored = storage.find_task_by_request(None, "r").await.unwrap();
    assert_eq!(Some(task.id), stored);
    assert_eq!(uploads(&engine), 0, "a repeat stages nothing");
}

#[tokio::test]
async fn size_limits_tell_clients_not_to_retry_anywhere() {
    let f = fixture_with(
        r#"
        [limits]
        max_download = "1b"
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        "#,
    )
    .await;
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(serve_with_shutdown(
        f.engine.clone(),
        addr,
        async {
            let _ = stopped.await;
        },
        AuthInterceptor::disabled(),
        None,
    ));
    let mut client = loop {
        match apollo_proto::legacy::inference_client::InferenceClient::connect(format!(
            "http://{addr}"
        ))
        .await
        {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    let too_large = |status: Status| {
        assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{status:?}");
        assert_eq!(
            status.metadata().get("grpc-retry-pushback-ms").unwrap(),
            "-1"
        );
        assert!(status.metadata().get(OVERLOADED_HEADER).is_none());
    };

    // Inline content (3 bytes) over the 1-byte cap.
    too_large(
        client
            .classify(classify_data(&["nsfw"], ""))
            .await
            .unwrap_err(),
    );
    // Inline content within the cap, announced as over it: refused the
    // same way as a stream announced so.
    let mut inline = classify_data(&["nsfw"], "");
    if let Some(apollo_proto::legacy::classify_request::Input::Media(m)) = &mut inline.input {
        m.source = Some(apollo_proto::legacy::media::Source::Data(vec![7]));
    }
    inline.expected_size = 2;
    let status = client.classify(inline).await.unwrap_err();
    assert!(status.message().contains("expected_size 2"), "{status:?}");
    too_large(status);
    // A stream that passes its init check, then goes over the cap.
    use apollo_proto::ModelList;
    use apollo_proto::legacy::{ClassifyChunk, ClassifyStreamInit, classify_stream_init};
    let chunks = vec![
        ClassifyChunk {
            payload: Some(Payload::Init(ClassifyStreamInit {
                kind: apollo_proto::MediaKind::Image as i32,
                run: Some(classify_stream_init::Run::Models(ModelList {
                    names: vec!["nsfw".into()],
                })),
                ..Default::default()
            })),
        },
        ClassifyChunk {
            payload: Some(Payload::Data(vec![1, 2, 3])),
        },
    ];
    too_large(
        client
            .classify_stream(futures::stream::iter(chunks))
            .await
            .unwrap_err(),
    );
    // An announced size over the cap: refused on the init frame alone,
    // without waiting for content that never comes.
    use futures::StreamExt;
    let announced = futures::stream::iter(vec![ClassifyChunk {
        payload: Some(Payload::Init(ClassifyStreamInit {
            kind: apollo_proto::MediaKind::Image as i32,
            run: Some(classify_stream_init::Run::Models(ModelList {
                names: vec!["nsfw".into()],
            })),
            expected_size: 2,
            ..Default::default()
        })),
    }])
    .chain(futures::stream::pending());
    let status = tokio::time::timeout(Duration::from_secs(10), client.classify_stream(announced))
        .await
        .expect("refused before any content")
        .unwrap_err();
    assert!(status.message().contains("expected_size 2"), "{status:?}");
    too_large(status);
    assert_eq!(uploads(&f.engine), 0);
    let _ = stop.send(());
}

#[tokio::test]
async fn a_repeated_request_id_returns_the_callers_existing_task() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    let mut earlier = stored_task("earlier", Some("alice"));
    earlier.request_id = Some("upload-42".into());
    earlier.metadata = [("ref".to_string(), "42".to_string())].into();
    f.storage.create_task(&earlier, None, None).await.unwrap();

    let task = svc
        .classify(as_caller(
            classify_data(&["m"], "upload-42"),
            Some("alice"),
            false,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.id, "earlier");
    assert_eq!(task.request_id, "upload-42");
    assert_eq!(task.metadata["ref"], "42");
    assert_eq!(task.state(), apollo_proto::TaskState::Queued);
    assert_eq!(uploads(&f.engine), 0, "a repeat stages nothing");

    // Bob's request with the same key is his own (and fails validation).
    let err = svc
        .classify(as_caller(
            classify_data(&["m"], "upload-42"),
            Some("bob"),
            false,
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

#[tokio::test]
async fn a_repeated_request_id_with_other_content_is_refused() {
    let f = fixture_with(NSFW).await;
    let (mut client, stop) = served(&f.engine).await;
    let data = vec![1, 2, 3];
    let first = client
        .classify_stream(stream_of(&data, |i| i.request_id = "upload-7".into()))
        .await
        .unwrap()
        .into_inner();

    // The same content again: the same task.
    let same = client
        .classify_stream(stream_of(&data, |i| {
            i.request_id = "upload-7".into();
            i.expected_blake3 = blake3_hex(&data);
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(same.id, first.id);
    let mut inline = classify_data(&["nsfw"], "upload-7");
    inline.expected_blake3 = blake3_hex(&data);
    assert_eq!(
        client.classify(inline).await.unwrap().into_inner().id,
        first.id
    );

    // Other content under the same key: refused before it is read.
    let status = client
        .classify_stream(stream_of(&[4, 5, 6], |i| {
            i.request_id = "upload-7".into();
            i.expected_blake3 = blake3_hex(&[4, 5, 6]);
        }))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
    assert_eq!(
        status.message(),
        "request_id 'upload-7' was already used for other content"
    );
    let mut inline = classify_data(&["nsfw"], "upload-7");
    if let Some(apollo_proto::legacy::classify_request::Input::Media(m)) = &mut inline.input {
        m.source = Some(apollo_proto::legacy::media::Source::Data(vec![4, 5, 6]));
    }
    inline.expected_blake3 = blake3_hex(&[4, 5, 6]);
    let status = client.classify(inline).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");

    // Inline content is held to its own expectations first: the same
    // content with a wrong expected hash is a bad request, not a reuse;
    // other content expected to be the earlier one is refused too.
    let mut inline = classify_data(&["nsfw"], "upload-7");
    inline.expected_blake3 = blake3_hex(&[4, 5, 6]);
    let status = client.classify(inline).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");
    assert!(
        status.message().contains("does not match expected_blake3"),
        "{status:?}"
    );
    let mut inline = classify_data(&["nsfw"], "upload-7");
    if let Some(apollo_proto::legacy::classify_request::Input::Media(m)) = &mut inline.input {
        m.source = Some(apollo_proto::legacy::media::Source::Data(vec![4, 5, 6]));
    }
    inline.expected_blake3 = blake3_hex(&data);
    let status = client.classify(inline).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");

    // Without an expected hash a repeat is answered as before.
    let repeat = client
        .classify_stream(stream_of(&[4, 5, 6], |i| i.request_id = "upload-7".into()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(repeat.id, first.id);

    // A task whose content isn't known yet (a URL not fetched yet) is
    // returned whatever is expected.
    let mut earlier = stored_task("earlier", None);
    earlier.request_id = Some("by-url".into());
    f.storage.create_task(&earlier, None, None).await.unwrap();
    let task = client
        .classify_stream(stream_of(&data, |i| {
            i.request_id = "by-url".into();
            i.expected_blake3 = blake3_hex(&[9]);
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.id, "earlier");
    let _ = stop.send(());
}
