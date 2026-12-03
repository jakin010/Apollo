use std::sync::Arc;
use std::time::Duration;

use apollo_domain::{ItemState, TaskState};
use apollo_storage::Fence;

use crate::testing::{Fixture, PLANTED, image, task};
use crate::{EngineError, Run, Submission};

#[tokio::test]
async fn cancel_never_overwrites_a_finished_task() {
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

    f.engine.cancel("q").await.unwrap();
    f.engine.cancel("c").await.unwrap();
    let q = f.storage.get_task("q").await.unwrap().unwrap();
    let c = f.storage.get_task("c").await.unwrap().unwrap();
    assert_eq!(q.state, TaskState::Cancelled);
    assert_eq!(c.state, TaskState::Completed);

    assert!(matches!(
        f.engine.cancel("missing").await,
        Err(EngineError::UnknownTask(_))
    ));
}

#[tokio::test]
async fn cancelled_task_upload_is_removed_once_its_item_stops() {
    let f = Fixture::new().await;
    let upload = f.engine.staged_upload("cancel.bin");
    f.storage
        .create_task(
            &task(
                "t",
                TaskState::Processing,
                ItemState::Processing,
                Some(upload.clone()),
            ),
            None,
            None,
        )
        .await
        .unwrap();

    f.engine.cancel("t").await.unwrap();
    // The item is still running: its upload must survive.
    f.engine.rollup_task_state("t").await;
    assert!(upload.exists());

    // The item reaches its cancellation checkpoint (what cancel_item persists).
    f.storage
        .set_item_state(
            "t",
            0,
            ItemState::Cancelled,
            None,
            Fence::Unchecked,
            PLANTED,
        )
        .await
        .unwrap();
    f.engine.rollup_task_state("t").await;
    assert!(
        !upload.exists(),
        "cancelled task's upload should be removed"
    );
    let t = f.storage.get_task("t").await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Cancelled);
}

#[tokio::test]
async fn a_cancelled_item_waiting_for_a_slot_gives_back_its_place() {
    let f = Fixture::with_config(
        r#"
        [app]
        max_concurrent = 1
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        max_pending = 1
        "#,
    )
    .await;
    // The only slot is taken, so the submitted item waits for it.
    let held = f.engine.inner.gate.clone().acquire(0).await;
    let task = f
        .engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap();
    for _ in 0..200 {
        if f.engine.status().await.slots_waiting == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        f.engine.status().await.slots_waiting,
        1,
        "the item is waiting for the slot"
    );
    assert!(matches!(
        f.engine
            .check_submission(&image(), &Run::Models(vec!["nsfw".into()])),
        Err(EngineError::Overloaded { .. })
    ));

    // Cancelling frees its place at once, though no slot has come free.
    f.engine.cancel(&task.id).await.unwrap();
    f.engine.in_flight_drops_to_zero().await;
    let status = f.engine.status().await;
    assert_eq!((status.slots_busy, status.slots_waiting), (1, 0));
    f.engine
        .check_submission(&image(), &Run::Models(vec!["nsfw".into()]))
        .unwrap();
    let stored = f.storage.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Cancelled);
    assert_eq!(stored.items[0].state, ItemState::Cancelled);

    drop(held);
    assert_eq!(f.engine.status().await.slots_busy, 0);
}

#[tokio::test]
async fn a_cancel_landing_with_a_slot_wins() {
    let f = Fixture::with_config("[app]\nmax_concurrent = 1\n").await;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for _ in 0..50 {
        let held = f.engine.inner.gate.clone().acquire(0).await;
        let mut wait = Box::pin(f.engine.slot_or_cancel(0, &cancel));
        assert!(futures::poll!(wait.as_mut()).is_pending());
        // The cancel and the free slot both arrive before the wait runs again.
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        f.engine.inner.cancelled.notify_waiters();
        drop(held);
        assert!(
            wait.await.is_none(),
            "a cancelled item never takes the slot"
        );
        assert_eq!(
            f.engine.inner.gate.snapshot(),
            (1, 0, 0),
            "and it isn't lost"
        );
        cancel.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_cancel_ends_a_retry_backoff_at_once() {
    let f = Fixture::new().await;
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sleeping = tokio::spawn({
        let engine = f.engine.clone();
        let cancel = cancel.clone();
        async move {
            engine
                .sleep_or_cancel(Duration::from_secs(30), &cancel)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    f.engine.inner.cancelled.notify_waiters();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), sleeping)
        .await
        .expect("the backoff ended on cancel")
        .unwrap();
    assert!(cancelled);
    // Uncancelled, it sleeps the whole time.
    let plain = std::sync::atomic::AtomicBool::new(false);
    assert!(
        !f.engine
            .sleep_or_cancel(Duration::from_millis(20), &plain)
            .await
    );
}
