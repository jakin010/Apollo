use std::sync::Arc;
use std::time::Duration;

use apollo_domain::{ItemState, TaskState};

use crate::Engine;
use crate::testing::{Fixture, NSFW, Recorder, config_in, task};

#[tokio::test]
async fn status_reports_tasks_queue_and_models() {
    let f = Fixture::new().await;
    f.storage
        .create_task(
            &task("q", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();
    f.storage
        .create_task(
            &task("c", TaskState::Completed, ItemState::Completed, None),
            None,
            None,
        )
        .await
        .unwrap();
    f.storage
        .create_task(
            &task("c2", TaskState::Completed, ItemState::Completed, None),
            None,
            None,
        )
        .await
        .unwrap();

    let s = f.engine.status().await;
    let stored = s.stored.expect("the database answered");
    assert_eq!(
        stored.tasks,
        crate::TaskCounts {
            queued: 1,
            completed: 2,
            ..Default::default()
        }
    );
    assert_eq!(
        (s.items_in_flight, s.slots_busy, s.slots_waiting),
        (0, 0, 0)
    );
    assert!(s.slots_total >= 1);
    assert_eq!(stored.webhooks_pending, None, "no webhook configured");
    assert!(s.models.is_empty(), "fixture configures no models");
}

#[tokio::test]
async fn status_waits_for_the_database_at_most_5_s() {
    for (timeout, limit) in [(30, 5), (0, 5), (5, 5), (1, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, NSFW);
        config.database.timeout = timeout;
        let sqlite = apollo_storage::open(&config.database).await.unwrap();
        let (stalled, gate) = crate::testing::Stalled::new(sqlite);
        // With a webhook, so both counts are read.
        let sink = Arc::new(Recorder::default());
        let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink)).unwrap();
        let limit = Duration::from_secs(limit);
        let waited = |at: tokio::time::Instant| {
            let waited = at.elapsed();
            assert!(
                waited >= limit && waited < limit + Duration::from_millis(100),
                "[database].timeout = {timeout}: waited {waited:?}"
            );
        };

        // The database hangs: on a paused clock, each wait ends at the limit.
        gate.shut();
        tokio::time::pause();
        let at = tokio::time::Instant::now();
        assert_eq!(engine.status().await.stored, None);
        waited(at);
        let at = tokio::time::Instant::now();
        let text = engine.metrics_text().await;
        waited(at);
        assert!(
            text.lines().any(|l| l == "apollo_metrics_database_ok 0"),
            "{text}"
        );
        tokio::time::resume();
        gate.open();
    }
}

#[tokio::test]
async fn status_shows_the_resolved_app_device() {
    let f = Fixture::with_config(&format!("[app]\ndevice = \"cpu\"\n{NSFW}")).await;
    assert_eq!(f.engine.status().await.device, "cpu");
}

#[tokio::test]
async fn an_app_device_that_cannot_open_fails_the_engine_build() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &format!("[app]\ndevice = \"cuda:7\"\n{NSFW}"));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let Err(error) = Engine::new(Arc::new(config), storage, None) else {
        panic!("an engine on `cuda:7` was built");
    };
    let crate::EngineError::Config(message) = &error else {
        panic!("expected a config error, got {error}");
    };
    assert!(
        message.starts_with("model `nsfw`: device `cuda:7` from `[app].device` "),
        "{message}"
    );
}
