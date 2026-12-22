//! URL downloads on the engine handle: a cancel ends one at once, and one
//! that times out fails its task naming the setting.

use std::collections::BTreeMap;
use std::time::Duration;

use apollo_domain::plan::PlanChoice;
use apollo_domain::task::RunProfile;
use apollo_domain::{Input, TaskState, Url};
use tokio::io::AsyncReadExt;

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
