//! The handle's metrics text.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskState;

use super::fixture::{Tiny, classify};
use crate::lifecycle::Engine;
use crate::testing::config::CLASSIFY;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread")]
async fn the_metrics_text_shows_the_handle_s_tasks_refusals_loads_and_config() {
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (engine, _sink) = tiny.engine(scratch, CLASSIFY).await;
        let id = classify(&engine, "classify", &[]).await;
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        engine.inspect().idle().await;
        engine.note_refused("metrics");
        engine.note_refused("metrics");

        let text = engine.metrics_text().await;
        for line in [
            "apollo_metrics_database_ok 1\n",
            "apollo_tasks{state=\"completed\"} 1\n",
            "apollo_listener_refused_total{listener=\"metrics\"} 2\n",
            // The workers count into the handle's counters.
            "apollo_model_loads_total{model=\"vit\"} 1\n",
            "apollo_model_loaded{model=\"vit\"} 1\n",
            "apollo_config_generation 1\n",
            "apollo_items_in_flight 0\n",
        ] {
            assert!(text.contains(line), "{name}: {line}{text}");
        }

        engine.reload(tiny.config(scratch, CLASSIFY)).await.unwrap();
        let text = engine.metrics_text().await;
        assert!(
            text.contains("apollo_config_generation 2\n"),
            "{name}: {text}"
        );
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_within_leaves_the_database_counts_out_when_the_database_doesn_t_answer_in_time() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let config = Arc::new(tiny.config(&scratch, CLASSIFY));
    let (stalled, gate) = Stalled::new(scratch.store());
    let engine = Engine::new(config, Arc::new(stalled), None).unwrap();

    gate.shut();
    let text = engine.metrics_within(Duration::from_millis(100)).await;
    assert!(text.contains("apollo_metrics_database_ok 0\n"), "{text}");
    assert!(!text.contains("apollo_tasks{"), "{text}");
    // What needs no database is there.
    assert!(text.contains("apollo_config_generation 1\n"), "{text}");

    gate.open();
    let text = engine.metrics_within(WAIT).await;
    assert!(text.contains("apollo_metrics_database_ok 1\n"), "{text}");
    assert!(
        text.contains("apollo_tasks{state=\"queued\"} 0\n"),
        "{text}"
    );
    engine.shutdown().await;
}
