//! The handle's recovery, drain, shutdown and hand-back.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskState;

use super::fixture::{Tiny, classify};
use crate::lifecycle::{Engine, Phase};
use crate::testing::config::CLASSIFY;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread")]
async fn a_drain_waits_for_the_runs_and_a_hand_back_leaves_later_tasks_to_the_next_start() {
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (engine, _sink) = tiny.engine(scratch, CLASSIFY).await;
        let ran = classify(&engine, "classify", &[]).await;
        assert!(engine.drain(Some(WAIT)).await, "{name}");
        assert_eq!(engine.lifecycle().phase(), Phase::Draining, "{name}");
        let inspect = engine.inspect();
        assert_eq!(inspect.runs(), 0, "{name}");
        assert_eq!(
            inspect.task(&ran).await.unwrap().state,
            TaskState::Completed,
            "{name}"
        );
        inspect.idle().await;

        engine.lifecycle().stopping();
        assert!(engine.hand_back().await, "{name}");
        // Submitted after the stop's hand-back: stored, its claim handed
        // back at once and its place given back.
        let left = classify(&engine, "classify", &[]).await;
        inspect.in_flight_drops_to_zero().await;
        assert_eq!(inspect.runs(), 0, "{name}");
        assert_eq!(
            inspect.task(&left).await.unwrap().state,
            TaskState::Queued,
            "{name}"
        );
        // A wait ends once the lifecycle stops.
        let read = engine.wait_for(&left, WAIT).await.unwrap().unwrap();
        assert_eq!(read.state, TaskState::Queued, "{name}");
        let node = engine.node().to_string();
        drop(engine);

        // The same node's next start resumes it.
        let config = Arc::new(tiny.config(scratch, CLASSIFY));
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        let restarted = Engine::with_node(config, store, None, node).unwrap();
        assert_eq!(restarted.recover().await.unwrap(), 1, "{name}");
        let task = restarted.wait_for(&left, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        restarted.inspect().idle().await;
        restarted.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_last_handle_after_recovery_stops_the_takeover_loop() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let mut config = tiny.config(&scratch, CLASSIFY);
    // A takeover pass every third of a second.
    config.database.lease_secs = 1;
    let (stalled, gate) = Stalled::new_shared(scratch.store());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), None).unwrap();
    assert_eq!(engine.recover().await.unwrap(), 0);
    let before = gate.calls();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(gate.calls() > before, "the takeover loop reads the claims");

    drop(engine);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let dropped = gate.calls();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(gate.calls(), dropped, "no call after the drop");
}
