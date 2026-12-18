use apollo_proto::legacy::classify_chunk::Payload;
use apollo_proto::legacy::{ClassifyChunk, Task};
use tonic::Status;

use crate::inference::inference_service::InferenceService;
use crate::testing::{
    NSFW, blake3_hex, classify_data, fixture, fixture_with, served, staged, stream_of, uploads,
};

fn data_chunk(bytes: &[u8]) -> Result<ClassifyChunk, Status> {
    Ok(ClassifyChunk {
        payload: Some(Payload::Data(bytes.to_vec())),
    })
}

#[tokio::test]
async fn a_stream_dropped_mid_upload_removes_what_it_staged() {
    use futures::StreamExt;
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    let chunks = futures::stream::iter([data_chunk(b"abc")]).chain(futures::stream::pending());
    let staging =
        tokio::spawn(async move { svc.stage_stream(chunks, None, None).await.map(|_| ()) });
    staged(&f.engine, 1).await;
    // What hyper does with a handler whose client reset the stream.
    staging.abort();
    assert!(staging.await.unwrap_err().is_cancelled());
    staged(&f.engine, 0).await;
}

#[tokio::test]
async fn create_upload_dropped_at_any_point_leaves_no_file() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    for yields in 0..40 {
        let mut create = std::pin::pin!(svc.create_upload());
        for _ in 0..yields {
            if futures::poll!(create.as_mut()).is_ready() {
                break;
            }
            tokio::task::yield_now().await;
        }
    }
    staged(&f.engine, 0).await;
}

const STALLS: &str = "[limits]\nupload_idle_timeout = 1\n";

#[tokio::test]
async fn an_upload_that_stalls_is_ended_and_removed() {
    use futures::StreamExt;
    let f = fixture_with(STALLS).await;
    let svc = InferenceService::new(f.engine.clone());
    // Empty messages are no content: they don't keep the upload open.
    let empties = futures::stream::unfold((), |()| async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        Some((Ok(ClassifyChunk { payload: None }), ()))
    });
    let empty_data = futures::stream::unfold((), |()| async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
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
            std::time::Duration::from_secs(20),
            svc.stage_stream(chunks, None, None),
        )
        .await
        .expect(what)
        .map(|(_, total, _)| total)
        .unwrap_err();
        assert_eq!(stalled.code(), tonic::Code::DeadlineExceeded, "{what}");
        assert!(stalled.message().contains("upload_idle_timeout"), "{what}");
        assert_eq!(uploads(&f.engine), 0, "{what}");
    }
}

#[tokio::test]
async fn a_slow_upload_that_keeps_sending_is_kept() {
    use futures::StreamExt;
    let f = fixture_with(STALLS).await;
    let svc = InferenceService::new(f.engine.clone());
    // Longer altogether than the limit, each wait well under it.
    let chunks = futures::stream::iter(0..8).then(|_| async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        data_chunk(b"a")
    });
    let (staged, total, _) = svc.stage_stream(chunks, None, None).await.unwrap();
    assert_eq!(total, 8);
    staged.discard().await;
}

#[tokio::test]
async fn a_stream_that_never_sends_its_first_message_is_ended() {
    let f = fixture_with(STALLS).await;
    let (mut client, _stop) = served(&f.engine).await;
    let silent = client.classify_stream(futures::stream::pending::<ClassifyChunk>());
    let status = tokio::time::timeout(std::time::Duration::from_secs(20), silent)
        .await
        .expect("the server ends it")
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::DeadlineExceeded, "{status}");
}

#[tokio::test]
async fn without_a_limit_an_upload_may_stall() {
    use futures::StreamExt;
    let f = fixture_with("[limits]\nupload_idle_timeout = 0\n").await;
    let svc = InferenceService::new(f.engine.clone());
    let chunks = futures::stream::iter([data_chunk(b"abc")]).chain(futures::stream::pending());
    let staging = svc.stage_stream(chunks, None, None);
    let waited = tokio::time::timeout(std::time::Duration::from_millis(300), staging).await;
    assert!(waited.is_err(), "still waiting");
}

#[tokio::test]
async fn a_staged_stream_keeps_its_file_and_counts_its_bytes() {
    let f = fixture().await;
    let svc = InferenceService::new(f.engine.clone());
    let empty = Ok(ClassifyChunk { payload: None });
    let chunks = futures::stream::iter([data_chunk(b"ab"), empty, data_chunk(b"cde")]);
    let (staged, total, _) = svc.stage_stream(chunks, None, None).await.unwrap();
    assert_eq!(total, 5);
    assert_eq!(std::fs::read(staged.path()).unwrap(), b"abcde");
    staged.discard().await;
    assert_eq!(uploads(&f.engine), 0);
}

#[tokio::test]
async fn a_refused_stream_leaves_no_upload() {
    let f = fixture_with("[limits]\nmax_download = \"1kb\"\n").await;
    let svc = InferenceService::new(f.engine.clone());
    let init = || {
        Ok(ClassifyChunk {
            payload: Some(Payload::Init(
                apollo_proto::legacy::ClassifyStreamInit::default(),
            )),
        })
    };
    let cases: [(&str, Vec<_>, tonic::Code); 5] = [
        ("no frames", vec![], tonic::Code::InvalidArgument),
        (
            "only empty frames",
            vec![Ok(ClassifyChunk { payload: None })],
            tonic::Code::InvalidArgument,
        ),
        (
            "a second init frame",
            vec![data_chunk(b"abc"), init()],
            tonic::Code::InvalidArgument,
        ),
        (
            "more than the upload limit",
            vec![data_chunk(&[0; 600]), data_chunk(&[0; 600])],
            tonic::Code::ResourceExhausted,
        ),
        (
            "a client error mid-upload",
            vec![
                data_chunk(b"abc"),
                Err(Status::cancelled("client went away")),
            ],
            tonic::Code::Cancelled,
        ),
    ];
    for (what, chunks, code) in cases {
        let refused = svc
            .stage_stream(futures::stream::iter(chunks), None, None)
            .await
            .map(|(_, total, _)| total)
            .unwrap_err();
        assert_eq!(refused.code(), code, "{what}: {refused}");
        assert_eq!(uploads(&f.engine), 0, "{what}");
    }
}

#[tokio::test]
async fn an_upload_is_checked_against_its_expected_hash_and_size() {
    let f = fixture_with(NSFW).await;
    let (mut client, stop) = served(&f.engine).await;
    // Not an image: an accepted task fails at decode, before any model.
    let data = b"not an image, eleven bytes over".to_vec();
    let hash = blake3_hex(&data);
    let size = data.len() as u64;
    let refused = |r: Result<tonic::Response<Task>, Status>| {
        let status = r.unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");
        status.message().to_string()
    };

    // Fewer bytes than expected.
    let short = refused(
        client
            .classify_stream(stream_of(&data, |i| i.expected_size = size + 1))
            .await,
    );
    assert!(short.contains(&format!("received {size} bytes")), "{short}");
    // More bytes than expected: refused as soon as they arrive.
    let long = refused(
        client
            .classify_stream(stream_of(&data, |i| i.expected_size = size - 1))
            .await,
    );
    assert!(long.contains("more than expected_size"), "{long}");
    // Other content than expected: the message names the received hash.
    let other = refused(
        client
            .classify_stream(stream_of(&data, |i| {
                i.expected_blake3 = blake3_hex(b"something else");
                i.expected_size = size;
            }))
            .await,
    );
    assert!(other.contains("does not match expected_blake3"), "{other}");
    assert!(other.contains(&hash), "{other}");
    // Not a BLAKE3 hash.
    refused(
        client
            .classify_stream(stream_of(&data, |i| i.expected_blake3 = "abc".into()))
            .await,
    );
    // Inline content is checked the same way.
    let mut inline = classify_data(&["nsfw"], "");
    inline.expected_blake3 = blake3_hex(b"something else");
    refused(client.classify(inline).await);
    let mut inline = classify_data(&["nsfw"], "");
    inline.expected_size = 4;
    refused(client.classify(inline).await);
    // A URL's content isn't in the request to check.
    let mut url = classify_data(&["nsfw"], "");
    if let Some(apollo_proto::legacy::classify_request::Input::Media(m)) = &mut url.input {
        m.source = Some(apollo_proto::legacy::media::Source::Url(
            "https://x/a.png".into(),
        ));
    }
    url.expected_size = 3;
    let msg = refused(client.classify(url).await);
    assert!(msg.contains("only apply to `media.data`"), "{msg}");
    assert_eq!(uploads(&f.engine), 0, "a refused upload is not kept");
    let all = apollo_storage::TaskQuery {
        owner: None,
        states: vec![],
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    };
    let queued = f.storage.list_tasks(&all).await.unwrap().tasks;
    assert!(queued.is_empty(), "nothing was queued: {queued:?}");

    // The content expected, in either case: the task has its hash from
    // the start.
    let task = client
        .classify_stream(stream_of(&data, |i| {
            i.expected_blake3 = hash.to_ascii_uppercase();
            i.expected_size = size;
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.content_hash, hash);
    let stored = f.storage.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(stored.items[0].content_hash.as_deref(), Some(hash.as_str()));
    // So does one with nothing to check, and inline content.
    let task = client
        .classify_stream(stream_of(&data, |_| {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(task.content_hash, hash);
    let mut inline = classify_data(&["nsfw"], "");
    inline.expected_blake3 = blake3_hex(&[1, 2, 3]);
    inline.expected_size = 3;
    let task = client.classify(inline).await.unwrap().into_inner();
    assert_eq!(task.content_hash, blake3_hex(&[1, 2, 3]));
    let _ = stop.send(());
}
