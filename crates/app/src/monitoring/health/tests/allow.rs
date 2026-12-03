use std::time::Instant;

use apollo_engine::Lifecycle;
use tokio::net::TcpStream;

use crate::monitoring::health::start;
use crate::testing::{PROMPT, closed, engine_in, get, health_config, start_health};

#[tokio::test]
async fn a_peer_not_in_health_allow_is_reset_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    // Before the engine exists, as at startup.
    let addr = start_health("allow = [\"127.0.0.2\"]\n", &lc).await;
    let stream = TcpStream::connect(addr).await.unwrap();
    assert!(closed(stream).await);

    // One family with the metrics listener's refusals, and every
    // listener's series from the start.
    let (engine, _) = engine_in(&dir, &lc, false).await;
    engine.note_refused("metrics");
    let text = engine.metrics_text().await;
    let refused: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("apollo_listener_refused_total"))
        .collect();
    assert_eq!(
        refused,
        [
            "apollo_listener_refused_total{listener=\"agent\"} 0",
            "apollo_listener_refused_total{listener=\"health\"} 1",
            "apollo_listener_refused_total{listener=\"metrics\"} 1"
        ]
    );
}

#[tokio::test]
async fn a_peer_in_health_allow_is_answered() {
    let lc = Lifecycle::new();
    let addr = start_health("allow = [\"127.0.0.1\"]\n", &lc).await;
    let at = Instant::now();
    assert_eq!(get(addr, "/livez").await, (200, "ok\n".into()));
    assert!(at.elapsed() < PROMPT, "{:?}", at.elapsed());
}

#[tokio::test]
async fn a_health_allow_that_cannot_match_fails_the_start() {
    let lc = Lifecycle::new();
    let config = health_config("allow = [\"10.0.0.0/8\"]\n");
    let err = start(&config, &lc).await.unwrap_err().to_string();
    assert!(
        err.starts_with("health.allow: no entry can match on 127.0.0.1:"),
        "{err}"
    );
    // Off: nothing is bound.
    let mut config = health_config("");
    config.health.enabled = false;
    assert!(start(&config, &lc).await.unwrap().is_none());
}
