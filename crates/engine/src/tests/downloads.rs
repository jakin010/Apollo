use std::time::Duration;

use apollo_domain::{Input, ItemState};

use crate::testing::{Fixture, pdq_config, wait_terminal};
use crate::{Run, Submission};

/// Listens on 127.0.0.1 and answers nothing. The listener and an image URL on it.
async fn silent_server() -> (tokio::net::TcpListener, Input) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let input = Input::Image(apollo_domain::Url {
        main: format!("http://127.0.0.1:{port}/a.png"),
        fallback: None,
    });
    (listener, input)
}

#[tokio::test]
async fn a_cancel_ends_a_download_at_once_and_frees_its_slot() {
    use tokio::io::AsyncReadExt;
    let (f, _gate) = Fixture::failing(|dir| {
        format!(
            "[limits]\nblock_private_ips = false\n{}",
            pdq_config(dir, 1)
        )
    })
    .await;
    let (engine, storage) = (f.engine, f.storage);
    let (listener, input) = silent_server().await;
    let submission = Submission {
        input,
        run: Run::hash_only(),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let (mut socket, _) = listener.accept().await.unwrap();

    engine.cancel(&id).await.unwrap();
    // The connection closes: the download was dropped, not left waiting.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut rest))
        .await
        .expect("the download stopped")
        .ok();
    // The item counts as in flight until it is stored as cancelled.
    engine.in_flight_drops_to_zero().await;
    let task = wait_terminal(&storage, &id).await;
    assert_eq!(task.items[0].state, ItemState::Cancelled, "{task:?}");
}

#[tokio::test]
async fn a_download_that_times_out_is_retried_then_fails_naming_the_setting() {
    let (f, _gate) = Fixture::failing(|dir| {
        format!(
            "[app]\nmax_retries = 1\n\
             [limits]\nblock_private_ips = false\nconnect_timeout = 0\nread_timeout = 1\n{}",
            pdq_config(dir, 1)
        )
    })
    .await;
    let (engine, storage) = (f.engine, f.storage);
    let (_listener, input) = silent_server().await;
    let task = engine.run_to_end(&storage, input, Run::hash_only()).await;
    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
    let message = &item.error.as_ref().unwrap().message;
    assert!(message.contains("[limits].read_timeout"), "{message}");
}
