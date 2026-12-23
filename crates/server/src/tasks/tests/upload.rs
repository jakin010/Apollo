use std::time::Duration;

use apollo_domain::MediaKind;
use apollo_proto::classify_chunk::Payload;
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{ClassifyChunk, source};
use apollo_storage::TaskSpec;
use futures::StreamExt;
use tonic::{Code, Request, Status};

use crate::tasks::TasksService;
use crate::testing::{NSFW, blake3_bytes, classify_bytes, tasks_fixture, tasks_stream_of};

fn data_chunk(bytes: &[u8]) -> Result<ClassifyChunk, Status> {
    Ok(ClassifyChunk {
        payload: Some(Payload::Data(bytes.to_vec())),
    })
}

const STALLS: &str = "[limits]\nupload_idle_timeout = 1\n";

#[tokio::test]
async fn a_stream_dropped_mid_upload_removes_what_it_staged() {
    let f = tasks_fixture("").await;
    let svc = TasksService::new(f.engine.clone());
    let chunks = futures::stream::iter([data_chunk(b"abc")]).chain(futures::stream::pending());
    let staging = tokio::spawn(async move {
        svc.stage_stream(chunks, MediaKind::Image, None)
            .await
            .map(|_| ())
    });
    f.staged(1).await;
    // What hyper does with a handler whose client reset the stream.
    staging.abort();
    assert!(staging.await.unwrap_err().is_cancelled());
    f.staged(0).await;
    f.idle().await;
}

#[tokio::test]
async fn an_upload_that_stalls_is_ended_and_removed() {
    let f = tasks_fixture(STALLS).await;
    let svc = TasksService::new(f.engine.clone());
    // Empty messages are no content: they don't keep the upload open.
    let empties = futures::stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((Ok(ClassifyChunk { payload: None }), ()))
    });
    let empty_data = futures::stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((data_chunk(b""), ()))
    });
    let rests = [
        ("silence", futures::stream::pending().boxed()),
        ("empty messages", empties.boxed()),
        ("empty data", empty_data.boxed()),
    ];
    for (what, rest) in rests {
        let chunks = futures::stream::iter([data_chunk(b"abc")]).chain(rest);
        let stalled = tokio::time::timeout(
            Duration::from_secs(20),
            svc.stage_stream(chunks, MediaKind::Image, None),
        )
        .await
        .expect(what)
        .map(|staged| staged.size())
        .unwrap_err();
        assert_eq!(stalled.code(), Code::DeadlineExceeded, "{what}");
        assert!(stalled.message().contains("upload_idle_timeout"), "{what}");
        assert_eq!(f.uploads(), 0, "{what}");
    }
    f.idle().await;
}

#[tokio::test]
async fn a_slow_upload_that_keeps_sending_is_kept() {
    let f = tasks_fixture(STALLS).await;
    let svc = TasksService::new(f.engine.clone());
    // Longer altogether than the limit, each wait well under it.
    let chunks = futures::stream::iter(0..8).then(|_| async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        data_chunk(b"a")
    });
    let staged = svc
        .stage_stream(chunks, MediaKind::Image, None)
        .await
        .unwrap();
    assert_eq!(staged.size(), 8);
    drop(staged);
    assert_eq!(f.uploads(), 0, "an upload no task took is removed");
    f.idle().await;
}

#[tokio::test]
async fn a_stream_that_never_sends_its_first_message_is_ended() {
    let f = tasks_fixture(STALLS).await;
    let (mut client, stop) = f.served().await;
    let silent = client.classify_stream(futures::stream::pending::<ClassifyChunk>());
    let status = tokio::time::timeout(Duration::from_secs(20), silent)
        .await
        .expect("the server ends it")
        .unwrap_err();
    assert_eq!(status.code(), Code::DeadlineExceeded, "{status}");
    let _ = stop.send(());
    f.idle().await;
}

#[tokio::test]
async fn without_a_limit_an_upload_may_stall() {
    let f = tasks_fixture("[limits]\nupload_idle_timeout = 0\n").await;
    let svc = TasksService::new(f.engine.clone());
    let chunks = futures::stream::iter([data_chunk(b"abc")]).chain(futures::stream::pending());
    let staging = svc.stage_stream(chunks, MediaKind::Image, None);
    let waited = tokio::time::timeout(Duration::from_millis(300), staging).await;
    assert!(waited.is_err(), "still waiting");
    f.staged(0).await;
    f.idle().await;
}

#[tokio::test]
async fn a_staged_stream_keeps_its_file_and_counts_its_bytes() {
    let f = tasks_fixture("").await;
    let svc = TasksService::new(f.engine.clone());
    let empty = Ok(ClassifyChunk { payload: None });
    let chunks = futures::stream::iter([data_chunk(b"ab"), empty, data_chunk(b"cde")]);
    let staged = svc
        .stage_stream(chunks, MediaKind::Image, None)
        .await
        .unwrap();
    assert_eq!(staged.size(), 5);
    assert_eq!(std::fs::read(staged.path()).unwrap(), b"abcde");
    drop(staged);
    assert_eq!(f.uploads(), 0);
    f.idle().await;
}

#[tokio::test]
async fn a_refused_stream_leaves_no_upload() {
    let f = tasks_fixture("[limits]\nmax_download = \"1kb\"\n").await;
    let svc = TasksService::new(f.engine.clone());
    let init = || {
        Ok(ClassifyChunk {
            payload: Some(Payload::Init(apollo_proto::ClassifyStreamInit::default())),
        })
    };
    let cases: [(&str, Vec<_>, Code); 6] = [
        ("no frames", vec![], Code::InvalidArgument),
        (
            "only empty frames",
            vec![Ok(ClassifyChunk { payload: None })],
            Code::InvalidArgument,
        ),
        (
            "only empty data",
            vec![data_chunk(b""), data_chunk(b"")],
            Code::InvalidArgument,
        ),
        (
            "a second init frame",
            vec![data_chunk(b"abc"), init()],
            Code::InvalidArgument,
        ),
        (
            "more than the upload limit",
            vec![data_chunk(&[0; 600]), data_chunk(&[0; 600])],
            Code::ResourceExhausted,
        ),
        (
            "a client error mid-upload",
            vec![
                data_chunk(b"abc"),
                Err(Status::cancelled("client went away")),
            ],
            Code::Cancelled,
        ),
    ];
    for (what, chunks, code) in cases {
        let refused = svc
            .stage_stream(futures::stream::iter(chunks), MediaKind::Image, None)
            .await
            .map(|staged| staged.size())
            .unwrap_err();
        assert_eq!(refused.code(), code, "{what}: {refused}");
        assert_eq!(f.uploads(), 0, "{what}");
    }
    // A stream without its init frame first.
    for (what, chunks) in [
        ("an empty stream", vec![]),
        ("content first", vec![data_chunk(b"abc")]),
    ] {
        let refused = svc
            .classify_chunks(None, futures::stream::iter(chunks))
            .await
            .unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument, "{what}: {refused}");
    }
    assert_eq!(f.uploads(), 0);
    f.idle().await;
}

#[tokio::test]
async fn an_upload_is_checked_against_its_expected_hash_and_size() {
    let f = tasks_fixture(NSFW).await;
    let (mut client, stop) = f.served().await;
    // Not an image: an accepted task fails at decode, before any model.
    let data = b"not an image, eleven bytes over".to_vec();
    let hash = blake3::hash(&data).to_hex().to_string();
    let size = data.len() as u64;
    let refused = |r: Result<tonic::Response<apollo_proto::Task>, Status>| {
        let status = r.unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
        status.message().to_string()
    };
    let stream = |edit: &dyn Fn(&mut apollo_proto::ClassifyStreamInit)| {
        futures::stream::iter(tasks_stream_of(&data, edit).into_iter().map(Result::unwrap))
    };

    // Fewer bytes than expected.
    let short = refused(
        client
            .classify_stream(stream(&|i| i.expected_size = size + 1))
            .await,
    );
    assert!(
        short.contains(&format!("is {size} bytes, not the {}", size + 1)),
        "{short}"
    );
    // More bytes than expected: refused as soon as they arrive.
    let long = refused(
        client
            .classify_stream(stream(&|i| i.expected_size = size - 1))
            .await,
    );
    assert!(long.contains("more than expected_size"), "{long}");
    // Other content than expected: the message names both hashes.
    let other = refused(
        client
            .classify_stream(stream(&|i| {
                i.expected_blake3 = blake3_bytes(b"something else");
                i.expected_size = size;
            }))
            .await,
    );
    assert!(other.contains("`expected_blake3`"), "{other}");
    assert!(other.contains(&hash), "{other}");
    let expected = blake3::hash(b"something else").to_hex().to_string();
    assert!(other.contains(&expected), "{other}");
    // Not a BLAKE3 hash.
    let malformed = refused(
        client
            .classify_stream(stream(&|i| i.expected_blake3 = vec![1, 2, 3]))
            .await,
    );
    assert!(malformed.contains("32 bytes"), "{malformed}");
    // Inline content is checked the same way.
    let mut inline = classify_bytes(&["nsfw"], "", &data);
    if let Some(source) = &mut inline.source {
        source.expected_blake3 = blake3_bytes(b"something else");
    }
    let message = refused(client.classify(inline).await);
    assert!(message.contains(&hash), "{message}");
    let mut inline = classify_bytes(&["nsfw"], "", &data);
    if let Some(source) = &mut inline.source {
        source.expected_size = 4;
    }
    refused(client.classify(inline).await);
    // A URL's content isn't in the request to check.
    let mut url = classify_bytes(&["nsfw"], "", &data);
    if let Some(source) = &mut url.source {
        source.content = Some(source::Content::Url("https://x/a.png".into()));
        source.expected_size = 3;
    }
    let message = refused(client.classify(url).await);
    assert!(message.contains("only apply to `data`"), "{message}");
    f.staged(0).await;
    assert!(f.tasks().await.is_empty(), "nothing was stored");

    // The content expected, streamed or inline: accepted.
    client
        .classify_stream(stream(&|i| {
            i.expected_blake3 = blake3_bytes(&data);
            i.expected_size = size;
        }))
        .await
        .unwrap();
    client.classify_stream(stream(&|_| {})).await.unwrap();
    let mut inline = classify_bytes(&["nsfw"], "", &data);
    if let Some(source) = &mut inline.source {
        source.expected_blake3 = blake3_bytes(&data);
        source.expected_size = size;
    }
    client.classify(inline).await.unwrap();
    assert_eq!(f.tasks().await.len(), 3);
    let _ = stop.send(());
    f.idle().await;
}

#[tokio::test]
async fn a_classify_through_the_service_trait_stages_and_submits_inline_content() {
    let f = tasks_fixture(NSFW).await;
    let svc = TasksService::new(f.engine.clone());
    let task = svc
        .classify(Request::new(classify_bytes(&["nsfw"], "", &[1, 2, 3])))
        .await
        .unwrap()
        .into_inner();
    let input = f.store.task_input(&task.id).await.unwrap().unwrap();
    match input.input {
        TaskSpec::Input(apollo_domain::Input::Bytes { path, kind }) => {
            assert_eq!(kind, MediaKind::Image);
            assert_eq!(path.parent(), Some(f.engine.upload_dir().as_path()));
        }
        other => panic!("not an upload: {other:?}"),
    }
    f.idle().await;
}
