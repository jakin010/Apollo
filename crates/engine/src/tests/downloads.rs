//! URL downloads on the engine handle: a cancel ends one at once, one that
//! times out fails its task naming the setting, and one over the size limit
//! fails as content that can't be read.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, StepState, WorkClass};
use apollo_domain::{ErrorKind, Input, TaskState, Url};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{PDQ, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};

const WAIT: Duration = Duration::from_secs(60);

/// Listens on 127.0.0.1 and answers nothing. The listener and an image URL
/// on it.
async fn silent_server() -> (tokio::net::TcpListener, Input) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let input = Input::Image(Url {
        main: format!("http://127.0.0.1:{port}/a.png"),
        fallback: None,
    });
    (listener, input)
}

/// Answers every request on 127.0.0.1 with `response`. An image URL on it,
/// and the count of requests.
async fn answering_server(response: &'static [u8]) -> (Input, Arc<AtomicUsize>) {
    let (listener, input) = silent_server().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => head.extend_from_slice(&buf[..read]),
                }
            }
            socket.write_all(response).await.ok();
            socket.shutdown().await.ok();
        }
    });
    (input, requests)
}

/// The handle over [`PDQ`] with `limits` (lines of `[limits]`), private
/// addresses allowed; the folders it reads.
async fn engine(limits: &str) -> (Engine, TinyFolders) {
    let folders = TinyLive::new("").into_shared().1;
    let toml = format!("[limits]\nblock_private_ips = false\n{limits}\n{PDQ}");
    let config = config_in(folders.dir(), folders.models(), &toml);
    (Fixture::engine(config, None).await.unwrap(), folders)
}

/// Classify of `input` under the plan `hash`; the task's id.
async fn classify(engine: &Engine, input: Input) -> String {
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("hash".into()),
        content: Content::Input(input),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    engine.classify(submission, None).await.unwrap().id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_ends_a_download_at_once_and_frees_its_place() {
    let (engine, _folders) = engine("").await;
    let (listener, input) = silent_server().await;
    let id = classify(&engine, input).await;
    let (mut socket, _) = listener.accept().await.unwrap();

    engine.cancel(&id).await.unwrap();
    // The connection closes: the download was dropped, not left waiting.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut rest))
        .await
        .expect("the download stopped")
        .ok();
    let inspect = engine.inspect();
    inspect.in_flight_drops_to_zero().await;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Cancelled, "{task:?}");
    inspect.idle().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_times_out_fails_its_task_naming_the_setting() {
    let (engine, _folders) = engine("connect_timeout = 0\nread_timeout = 1").await;
    let (_listener, input) = silent_server().await;
    let id = classify(&engine, input).await;

    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    let message = &task.error.as_ref().unwrap().message;
    assert!(message.contains("[limits].read_timeout"), "{message}");
    let inspect = engine.inspect();
    inspect.in_flight_drops_to_zero().await;
    inspect.idle().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_over_the_size_limit_is_a_decode_error_and_a_404_a_fetch_error() {
    let (engine, _folders) = engine("max_download = \"10b\"").await;
    let by_length = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n";
    let by_body = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n\
        14\r\n01234567890123456789\r\n0\r\n\r\n";
    let missing = b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    for (response, kind, says) in [
        (
            by_length.as_slice(),
            ErrorKind::Decode,
            "content-length 100",
        ),
        (by_body, ErrorKind::Decode, "download exceeds limit"),
        (missing, ErrorKind::Fetch, "HTTP 404"),
    ] {
        let (input, requests) = answering_server(response).await;
        let id = classify(&engine, input).await;

        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{task:?}");
        let results = engine.inspect().results(&id).await;
        let [(_, step)] = results.as_slice() else {
            panic!("expected one step: {results:?}");
        };
        assert_eq!(step.state, StepState::Failed, "{step:?}");
        let error = step.error.as_ref().unwrap();
        assert_eq!(error.kind, kind, "{error:?}");
        assert!(error.message.contains(says), "{error:?}");
        assert_eq!(step.retries, 0, "{step:?}");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
    let inspect = engine.inspect();
    inspect.in_flight_drops_to_zero().await;
    inspect.idle().await;
    engine.shutdown().await;
}
