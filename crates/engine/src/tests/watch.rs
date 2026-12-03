use std::time::{Duration, Instant};

use apollo_domain::{ItemState, ModelResult, TaskState};
use apollo_storage::Fence;

use crate::EngineError;
use crate::testing::{Fixture, PLANTED, task};

#[tokio::test]
async fn a_watch_follows_a_task_until_it_finishes() {
    let f = Fixture::new().await;
    // Writes through the engine's storage are announced.
    let storage = f.engine.inner.storage.clone();
    storage
        .create_task(
            &task("w", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();

    let mut watch = f.engine.watch("w");
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Queued
    );

    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        storage
            .set_item_state(
                "w",
                0,
                ItemState::Processing,
                None,
                Fence::Unchecked,
                PLANTED,
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let done = ModelResult::skipped();
        storage
            .upsert_model_result("w", 0, "m", &done, Fence::Unchecked)
            .await
            .unwrap();
        storage
            .set_item_state(
                "w",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED,
            )
            .await
            .unwrap();
        storage
            .set_task_state("w", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap();
    });

    // Each write is announced: the watch keeps up well within the time it
    // would take to read the task again on its own.
    let mut states = Vec::new();
    tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(t) = watch.next().await.unwrap() {
            states.push(t.state);
        }
    })
    .await
    .expect("announced changes arrive at once");
    writer.await.unwrap();
    assert_eq!(states.last(), Some(&TaskState::Completed));
    assert!(states.len() >= 2, "{states:?}");
    assert!(watch.next().await.unwrap().is_none());
}

#[tokio::test]
async fn waiting_returns_the_finished_task_or_the_latest_state() {
    let f = Fixture::new().await;
    let storage = f.engine.inner.storage.clone();
    for id in ["slow", "fast"] {
        storage
            .create_task(
                &task(id, TaskState::Processing, ItemState::Processing, None),
                None,
                None,
            )
            .await
            .unwrap();
    }

    // Nothing happens to "slow": the wait ends with its current state.
    let started = std::time::Instant::now();
    let slow = f
        .engine
        .wait_for("slow", Duration::from_millis(100))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slow.state, TaskState::Processing);
    assert!(started.elapsed() >= Duration::from_millis(100));

    // "fast" finishes well within its wait, which returns at once.
    let s = storage.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        s.set_task_state("fast", TaskState::Failed, Fence::Unchecked)
            .await
            .unwrap();
    });
    let started = std::time::Instant::now();
    let fast = f
        .engine
        .wait_for("fast", Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fast.state, TaskState::Failed);
    // Announced, so well before a watch would read it again anyway.
    assert!(started.elapsed() < Duration::from_secs(1));

    assert!(
        f.engine
            .wait_for("missing", Duration::from_millis(10))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_watch_sees_changes_nobody_announced() {
    let f = Fixture::new().await;
    f.storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let mut watch = f.engine.watch("t");
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Processing
    );
    // Written past this engine, as another instance would: not announced.
    f.storage
        .set_item_state(
            "t",
            0,
            ItemState::Completed,
            None,
            Fence::Unchecked,
            PLANTED,
        )
        .await
        .unwrap();
    f.storage
        .set_task_state("t", TaskState::Completed, Fence::Unchecked)
        .await
        .unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(10), watch.next())
        .await
        .expect("the watch reads the task again")
        .unwrap()
        .unwrap();
    assert_eq!(seen.state, TaskState::Completed);
}

#[tokio::test]
async fn wait_for_returns_early_once_stopping() {
    let f = Fixture::new().await;
    f.storage
        .create_task(
            &task("w", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let waiting = tokio::spawn({
        let engine = f.engine.clone();
        async move { engine.wait_for("w", Duration::from_secs(30)).await }
    });
    // The drain delay leaves it waiting; the stop ends it, with the task as
    // it is.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.engine.lifecycle().drain());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished());
    f.engine.lifecycle().stopping();
    let now = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("the wait ends at the stop")
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(now.state, TaskState::Processing);

    // One that starts while stopping returns at once.
    let started = Instant::now();
    let now = f
        .engine
        .wait_for("w", Duration::from_secs(30))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(now.state, TaskState::Processing);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_task_watch_ends_shutting_down() {
    let f = Fixture::new().await;
    f.engine
        .inner
        .storage
        .create_task(
            &task("w", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();
    let mut watch = f.engine.watch("w");
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Queued
    );
    let next = tokio::spawn(async move { watch.next().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.engine.lifecycle().drain());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!next.is_finished(), "a drain doesn't end a watch");

    f.engine.lifecycle().stopping();
    let ended = tokio::time::timeout(Duration::from_secs(1), next)
        .await
        .expect("the watch ends at the stop")
        .unwrap();
    assert!(matches!(ended, Err(EngineError::ShuttingDown)), "{ended:?}");
    // One started while stopping ends at once.
    let mut late = f.engine.watch("w");
    let ended = late.next().await;
    assert!(matches!(ended, Err(EngineError::ShuttingDown)), "{ended:?}");
}
