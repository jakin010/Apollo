use std::time::Duration;

use apollo_proto::legacy::ClassifyRequest;
use tonic_health::pb::health_check_response::ServingStatus as Wire;

use crate::testing::{
    NSFW, classify_data, ends_within, fixture, fixture_with, held_upload, serve_stoppable, staged,
    stored_task,
};

async fn health_client(
    url: &str,
) -> tonic_health::pb::health_client::HealthClient<tonic::transport::Channel> {
    let channel = tonic::transport::Channel::from_shared(url.to_string())
        .unwrap()
        .connect()
        .await
        .unwrap();
    tonic_health::pb::health_client::HealthClient::new(channel)
}

fn health_request(name: &str) -> tonic_health::pb::HealthCheckRequest {
    tonic_health::pb::HealthCheckRequest {
        service: name.into(),
    }
}

#[tokio::test]
async fn an_open_health_watch_does_not_hold_the_drain() {
    let f = fixture().await;
    // No drain timeout: only the connections ending can end it.
    let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    let mut health = health_client(&url).await;
    let mut watch = health.watch(health_request("")).await.unwrap().into_inner();
    assert_eq!(
        watch.message().await.unwrap().unwrap().status(),
        Wire::Serving
    );

    let lc = f.engine.lifecycle();
    assert!(lc.drain());
    assert_eq!(
        watch.message().await.unwrap().unwrap().status(),
        Wire::NotServing
    );
    lc.stopping();
    // The stop clears the name, which ends the watch with OK.
    let end = tokio::time::timeout(Duration::from_secs(1), watch.message())
        .await
        .expect("the watch ends at the stop");
    assert!(end.unwrap().is_none());
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn calls_during_the_drain_delay_are_served() {
    let f = fixture_with(NSFW).await;
    f.storage
        .create_task(&stored_task("t", None), None, None)
        .await
        .unwrap();
    let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    let open = apollo_client::Client::connect(url.clone()).await.unwrap();
    let health = health_client(&url).await;

    assert!(f.engine.lifecycle().drain());
    // Calls on an open connection and on a new one are served.
    assert_eq!(open.get_task("t").await.unwrap().id, "t");
    let fresh = apollo_client::Client::connect(url.clone()).await.unwrap();
    assert_eq!(fresh.get_task("t").await.unwrap().id, "t");
    let task = fresh.classify(classify_data(&["nsfw"], "")).await.unwrap();
    assert!(!task.id.is_empty(), "a submission is accepted");
    // Health says not ready, but alive.
    let status = |name: &'static str| {
        let mut health = health.clone();
        async move {
            let answer = health.check(health_request(name)).await.unwrap();
            answer.into_inner().status()
        }
    };
    for _ in 0..100 {
        if status("readiness").await == Wire::NotServing {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(status("readiness").await, Wire::NotServing);
    assert_eq!(status("").await, Wire::NotServing);
    assert_eq!(status("liveness").await, Wire::Serving);

    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn the_grpc_port_refuses_connections_once_stopping() {
    let f = fixture_with(NSFW).await;
    let (url, addr, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    // A held upload keeps the server waiting past the stop.
    let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
    staged(&f.engine, 1).await;
    tokio::net::TcpStream::connect(addr)
        .await
        .expect("open before the stop");

    let lc = f.engine.lifecycle();
    lc.drain();
    lc.stopping();
    let stopped = std::time::Instant::now();
    loop {
        match tokio::net::TcpStream::connect(addr).await {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => break,
            outcome => {
                assert!(
                    stopped.elapsed() < Duration::from_secs(1),
                    "still not refused: {outcome:?}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    assert!(!served.is_finished(), "still waiting for the upload");

    lc.force();
    ends_within(served, Duration::from_secs(1)).await;
    let cut = tokio::time::timeout(Duration::from_secs(1), upload)
        .await
        .expect("the upload is cut")
        .unwrap();
    assert!(cut.is_err(), "{cut:?}");
}

#[tokio::test]
async fn watch_task_ends_unavailable_at_stop() {
    use futures::StreamExt;
    let f = fixture().await;
    f.storage
        .create_task(&stored_task("w", None), None, None)
        .await
        .unwrap();
    let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    let client = apollo_client::Client::connect(url).await.unwrap();
    let mut watch = client
        .watch_task("w", apollo_proto::legacy::ResultView::Summary)
        .await
        .unwrap();
    let first = watch.next().await.unwrap().unwrap();
    assert_eq!(first.state(), apollo_proto::TaskState::Queued);

    let lc = f.engine.lifecycle();
    assert!(lc.drain());
    let quiet = tokio::time::timeout(Duration::from_millis(100), watch.next()).await;
    assert!(quiet.is_err(), "a drain doesn't end the watch");
    lc.stopping();
    let ended = tokio::time::timeout(Duration::from_secs(1), watch.next())
        .await
        .expect("the watch ends at the stop")
        .unwrap();
    match ended {
        Err(apollo_client::ClientError::Status(s)) => {
            assert_eq!(s.code(), tonic::Code::Unavailable);
            assert_eq!(s.message(), "server stopping; watch again");
        }
        other => panic!("expected UNAVAILABLE, got {other:?}"),
    }
    assert!(watch.next().await.is_none());
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn a_waiting_classify_returns_early_at_stop() {
    let f = fixture().await;
    let mut earlier = stored_task("earlier", None);
    earlier.request_id = Some("r".into());
    f.storage.create_task(&earlier, None, None).await.unwrap();
    let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    let client = apollo_client::Client::connect(url).await.unwrap();
    let waiting = tokio::spawn(async move {
        let request = ClassifyRequest {
            wait_seconds: 60,
            ..classify_data(&["m"], "r")
        };
        client.classify(request).await
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    let lc = f.engine.lifecycle();
    assert!(lc.drain());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "a drain leaves it waiting");
    lc.stopping();
    let task = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("the wait ends at the stop")
        .unwrap()
        .unwrap();
    assert_eq!(task.id, "earlier");
    assert_eq!(task.state(), apollo_proto::TaskState::Queued);
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn the_drain_timeout_cuts_a_held_upload() {
    let f = fixture_with(NSFW).await;
    let timeout = Duration::from_millis(500);
    let (url, _, served) = serve_stoppable(&f.engine, timeout).await;
    let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
    staged(&f.engine, 1).await;

    let lc = f.engine.lifecycle();
    lc.drain();
    lc.stopping();
    let stopped = std::time::Instant::now();
    ends_within(served, Duration::from_secs(2)).await;
    assert!(stopped.elapsed() >= timeout, "{:?}", stopped.elapsed());
    let cut = tokio::time::timeout(Duration::from_secs(1), upload)
        .await
        .expect("the upload is cut with the server")
        .unwrap();
    assert!(cut.is_err(), "{cut:?}");
    // Its handler ended too, and removed what it staged.
    staged(&f.engine, 0).await;
}

#[tokio::test]
async fn a_second_signal_skips_the_drain() {
    let f = fixture_with(NSFW).await;
    // No drain timeout: without the second signal it would wait.
    let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
    staged(&f.engine, 1).await;

    let lc = f.engine.lifecycle();
    assert!(lc.drain());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!served.is_finished(), "draining");
    // What the app does on a second signal.
    assert!(!lc.drain());
    lc.force();
    ends_within(served, Duration::from_secs(1)).await;
    let cut = tokio::time::timeout(Duration::from_secs(1), upload)
        .await
        .expect("the upload is cut")
        .unwrap();
    assert!(cut.is_err(), "{cut:?}");
}

#[tokio::test]
async fn a_stop_with_watches_open_exits_within_the_budget() {
    use futures::StreamExt;
    let f = fixture().await;
    f.storage
        .create_task(&stored_task("w", None), None, None)
        .await
        .unwrap();
    let (delay, timeout) = (Duration::from_millis(200), Duration::from_secs(15));
    let (url, _, served) = serve_stoppable(&f.engine, timeout).await;
    let client = apollo_client::Client::connect(url.clone()).await.unwrap();
    let mut task_watch = client
        .watch_task("w", apollo_proto::legacy::ResultView::Summary)
        .await
        .unwrap();
    task_watch.next().await.unwrap().unwrap();
    let mut health = health_client(&url).await;
    let mut health_watches = Vec::new();
    for name in ["", "readiness", "liveness"] {
        let mut w = health
            .watch(health_request(name))
            .await
            .unwrap()
            .into_inner();
        w.message().await.unwrap().unwrap();
        health_watches.push(w);
    }

    // The app's stop: drain, the delay, stopping, then the hand-back.
    let started = std::time::Instant::now();
    let lc = f.engine.lifecycle();
    assert!(lc.drain());
    tokio::time::sleep(delay).await;
    lc.stopping();
    // The watches end, so the server doesn't wait for the deadline.
    ends_within(served, Duration::from_secs(2)).await;
    assert!(f.engine.hand_back().await, "handed back in time");
    let budget = delay + timeout + apollo_engine::HAND_BACK_LIMIT;
    assert!(started.elapsed() < budget);
    assert!(
        started.elapsed() < delay + Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );

    match task_watch.next().await.unwrap() {
        Err(apollo_client::ClientError::Status(s)) => {
            assert_eq!(s.code(), tonic::Code::Unavailable);
        }
        other => panic!("expected UNAVAILABLE, got {other:?}"),
    }
    for mut w in health_watches {
        // A NOT_SERVING from the drain, then the end.
        while let Some(update) = w.message().await.unwrap() {
            assert_eq!(update.status(), Wire::NotServing);
        }
    }
}
