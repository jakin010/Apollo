//! Transient failures of a fetch or a model, tried again up to
//! `[app].max_retries` times.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use apollo_domain::cancel::CancelToken;
use apollo_domain::task::StepState;
use apollo_domain::{ErrorKind, Input, Url};
use apollo_storage::Fence;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::fixture::{TOKEN, TWO_VITS, models_plan, planted, ppm, run_until, run_with, stored};
use crate::runner::{RunEnd, RunServices};
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

/// [`TWO_VITS`], downloading from loopback, with `max_retries`.
fn retrying(max_retries: u32) -> TinyLive {
    TinyLive::new(&format!(
        "[app]\nmax_retries = {max_retries}\n[limits]\nblock_private_ips = false\n{TWO_VITS}"
    ))
}

/// A loopback image URL whose first `failures` requests are answered with
/// `status`, and the rest with a tiny image; and the count of requests.
pub(super) async fn flaky_image(status: u16, failures: usize) -> (Input, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&requests);
    let body = Arc::new(ppm(8, 8, 0));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let n = counted.fetch_add(1, Ordering::SeqCst);
            let body = Arc::clone(&body);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => head.extend_from_slice(&buf[..read]),
                    }
                }
                let (line, body): (String, &[u8]) = if n < failures {
                    (format!("{status} Failing"), b"")
                } else {
                    ("200 OK".to_string(), &body)
                };
                let head = format!(
                    "HTTP/1.1 {line}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                if socket.write_all(head.as_bytes()).await.is_ok() {
                    socket.write_all(body).await.ok();
                }
                socket.shutdown().await.ok();
            });
        }
    });
    let input = Input::Image(Url {
        main: format!("http://127.0.0.1:{port}/flaky.ppm"),
        fallback: None,
    });
    (input, requests)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_url_that_fails_once_with_503_is_fetched_again_and_completes_with_one_retry() {
    let tiny = retrying(3);
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, requests) = flaky_image(503, 1).await;
    let task = planted(store.as_ref(), "t-once", &plan, input).await;
    let services = RunServices::default();

    let end = run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-once").await;
    assert_eq!(results["a"].state, StepState::Done);
    assert_eq!(results["a"].retries, 1);
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        services.metrics().fetch_failures.snapshot(),
        [(vec!["transient"], 1)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_url_that_keeps_failing_fails_after_max_retries() {
    let tiny = retrying(2);
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, requests) = flaky_image(503, usize::MAX).await;
    let task = planted(store.as_ref(), "t-down", &plan, input).await;

    let end = run_with(
        store.as_ref(),
        &tiny,
        &task,
        Fence::Claim(TOKEN),
        &RunServices::default(),
    )
    .await;

    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
    let results = stored(store.as_ref(), "t-down").await;
    assert_eq!(results["a"].state, StepState::Failed);
    assert_eq!(results["a"].retries, 2);
    assert_eq!(requests.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_retry_runs_before_the_step_fails() {
    let toml = format!("[app]\nmax_retries = 2\n[limits]\nblock_private_ips = false\n{TWO_VITS}");
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    let hook: LoadHook = Arc::new(move |label| {
        if label == "b" {
            counted.fetch_add(1, Ordering::SeqCst);
            panic!("no weights");
        }
    });
    let tiny = TinyLive::with_load_hook(&toml, &hook);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (down, fetches) = flaky_image(503, usize::MAX).await;
    let (up, _) = flaky_image(503, 0).await;
    for (id, model, input, tries, kind) in [
        ("t-fetch", "a", down, &fetches, ErrorKind::Fetch),
        ("t-model", "b", up, &loads, ErrorKind::ModelUnavailable),
    ] {
        let task = planted(store.as_ref(), id, &models_plan(&tiny, &[model]), input).await;

        let end = run_with(
            store.as_ref(),
            &tiny,
            &task,
            Fence::Claim(TOKEN),
            &RunServices::default(),
        )
        .await;

        let Ok(RunEnd::Failed(error)) = end else {
            panic!("{id}: {end:?}");
        };
        assert_eq!(error.kind, kind, "{id}: {error:?}");
        assert_eq!(tries.load(Ordering::SeqCst), 3, "{id}");
        let results = stored(store.as_ref(), id).await;
        assert_eq!(results[model].state, StepState::Failed, "{id}");
        assert_eq!(results[model].retries, 2, "{id}");
        assert_eq!(results[model].error, Some(error), "{id}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_max_retries_0_a_transient_failure_fails_at_once() {
    let tiny = retrying(0);
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, requests) = flaky_image(503, 1).await;
    let task = planted(store.as_ref(), "t-none", &plan, input).await;

    let end = run_with(
        store.as_ref(),
        &tiny,
        &task,
        Fence::Claim(TOKEN),
        &RunServices::default(),
    )
    .await;

    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
    assert_eq!(stored(store.as_ref(), "t-none").await["a"].retries, 0);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_404_is_not_fetched_again() {
    let tiny = retrying(3);
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, requests) = flaky_image(404, 1).await;
    let task = planted(store.as_ref(), "t-gone", &plan, input).await;
    let services = RunServices::default();

    let end = run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services).await;

    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
    assert_eq!(stored(store.as_ref(), "t-gone").await["a"].retries, 0);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        services.metrics().fetch_failures.snapshot(),
        [(vec!["permanent"], 1)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_during_the_wait_for_the_next_fetch_ends_the_run_cancelled() {
    let tiny = retrying(3);
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, requests) = flaky_image(503, usize::MAX).await;
    let task = planted(store.as_ref(), "t-cancel", &plan, input).await;
    let cancel = CancelToken::new();
    let firing = cancel.clone();
    tokio::spawn(async move {
        // The first try has failed by then; the wait before the next is 1 s.
        tokio::time::sleep(Duration::from_millis(400)).await;
        firing.cancel();
    });
    let services = RunServices::default();
    let started = Instant::now();

    let end = run_until(
        store.as_ref(),
        &tiny,
        &task,
        Fence::Claim(TOKEN),
        &services,
        &cancel,
    )
    .await;

    assert_eq!(end.unwrap(), RunEnd::Cancelled);
    assert!(started.elapsed() < Duration::from_millis(900));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let results = stored(store.as_ref(), "t-cancel").await;
    assert_eq!(results["a"].state, StepState::Cancelled);
    assert!(results["a"].error.is_none());
}
