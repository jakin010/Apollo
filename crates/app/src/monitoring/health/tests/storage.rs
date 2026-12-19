use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_engine::Lifecycle;
use apollo_engine::testing::stalled::Stalled;

use super::setup::{fetch, probe, spawn};
use crate::monitoring::health::Limits;
use crate::testing::{PROMPT, assert_in, engine_in, get};

#[tokio::test]
async fn probes_answer_while_storage_is_stalled() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (engine, _gate) = engine_in(&dir, &lc, true).await;
    // The engine waits on the store...
    let status = tokio::spawn(async move { engine.status_with_stored().await });
    lc.serving();
    let addr = spawn(&lc, Limits::default()).await;
    // ...and the probes don't.
    for (path, status, body) in [
        ("/livez", 200, "ok\n"),
        ("/readyz", 200, "ok\n"),
        ("/", 200, "ok\n"),
    ] {
        let at = Instant::now();
        assert_eq!(get(addr, path).await, (status, body.into()), "{path}");
        assert!(at.elapsed() < PROMPT, "{path}: {:?}", at.elapsed());
    }
    assert!(lc.drain());
    let at = Instant::now();
    assert_eq!(get(addr, "/readyz").await.0, 503);
    assert!(at.elapsed() < PROMPT, "{:?}", at.elapsed());
    assert!(!status.is_finished(), "the store answered");
}

#[tokio::test]
async fn probes_never_touch_storage() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (engine, gate) = engine_in(&dir, &lc, false).await;
    lc.serving();
    // Building the engine starts a maintenance pass, whose upload sweep
    // reads the store: wait until it has called and its calls have stopped.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = 0;
    let mut steady = 0;
    while seen == 0 || steady < 2 {
        assert!(Instant::now() < deadline, "the store calls never settled");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let calls = gate.calls();
        steady = if calls == seen { steady + 1 } else { 0 };
        seen = calls;
    }
    let addr = spawn(&lc, Limits::default()).await;
    let first = lc.load().sampled_at;
    let before = gate.calls();
    let paths = [
        "/livez",
        "/readyz",
        "/",
        "/readyz/strict",
        "/load",
        "/readyz?verbose",
        "/readyz/strict?verbose",
    ];
    for _ in 0..3 {
        for path in paths {
            assert_eq!(fetch(addr, path, "").await.0, 200, "{path}");
        }
    }
    // The engine's load samples meanwhile, without the store either.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_ne!(lc.load().sampled_at, first);
    assert_eq!(gate.calls(), before);
    // The store does count calls.
    engine.status_with_stored().await;
    assert!(gate.calls() > before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_out_for_every_instance_keeps_readyz_and_fails_strict_everywhere() {
    let mut fleet = Vec::new();
    for _ in 0..2 {
        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            "[app]\ncache_dir = \"{}\"\n[database]\nlease_secs = 1\n\
             [database.sqlite]\npath = \"{}\"\n",
            dir.path().display(),
            dir.path().join("apollo.db").display()
        );
        let config = toml.parse::<Config>().unwrap();
        let storage = apollo_storage::store::open(&config.database).await.unwrap();
        // As if shared: the engine keeps in touch, and reports it.
        let (stalled, gate) = Stalled::new_shared(storage);
        let lc = Lifecycle::new();
        let engine = apollo_engine::testing::offline_engine::offline_engine_with_lifecycle(
            Arc::new(config),
            Arc::new(stalled),
            None,
            "n".into(),
            lc.clone(),
        )
        .unwrap();
        // `recover` sweeps the upload directory.
        assert_in(&engine, &dir);
        engine.recover().await.unwrap();
        lc.serving();
        let addr = spawn(&lc, Limits::default()).await;
        assert_eq!(
            probe(addr, "/readyz/strict").await,
            (200, "ok\n".into(), false)
        );
        fleet.push((dir, engine, gate, lc, addr));
    }

    for (_, _, gate, ..) in &fleet {
        gate.shut();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while !fleet
        .iter()
        .all(|(.., lc, _)| lc.load().database.is_stale())
    {
        assert!(Instant::now() < deadline, "not stale everywhere");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for (.., lc, addr) in &fleet {
        assert_eq!(
            probe(*addr, "/readyz").await,
            (200, "ok degraded: database\n".into(), true)
        );
        let (status, body, _) = probe(*addr, "/readyz/strict").await;
        assert_eq!(status, 503);
        assert!(
            body.starts_with("not ready: database (no contact "),
            "{body}"
        );
        assert_eq!(lc.weight(), 1);
    }
    for (_, _, gate, ..) in &fleet {
        gate.open();
    }
}
