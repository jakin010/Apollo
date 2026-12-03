use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{ItemState, TaskState};
use apollo_storage::{Fence, Storage};

use crate::Submission;
use crate::testing::{Fixture, NSFW, PLANTED, Recorder, config_in, task};

#[tokio::test]
async fn with_webhooks_off_nothing_is_kept_to_send_later() {
    let f = Fixture::with_config(NSFW).await;
    let id = f
        .engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let task = f.storage.get_task(&id).await.unwrap().unwrap();
        if task.state == TaskState::Failed || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        f.storage.get_task(&id).await.unwrap().unwrap().state,
        TaskState::Failed
    );
    // The item's finish is recorded as handled (in the write that finished
    // it), so turning webhooks on later doesn't send events for tasks that
    // finished while they were off.
    let pending = f.storage.items_pending_webhook().await.unwrap();
    assert!(
        pending.is_empty(),
        "left pending with webhooks off: {pending:?}"
    );
}

/// A webhook receiver for the delivery tests: records events as [`Recorder`]
/// does, and of the finished ones holds the first for `hold_first` and
/// refuses the next `fail`.
#[derive(Default)]
struct Flaky {
    recorder: Recorder,
    hold_first: Duration,
    fail: std::sync::atomic::AtomicUsize,
    /// Finished events it was sent.
    attempts: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::WebhookSink for Flaky {
    async fn deliver(&self, event: &crate::TaskEvent) -> Result<(), crate::WebhookError> {
        use std::sync::atomic::Ordering;
        if event.kind != crate::EventKind::Finished {
            return self.recorder.deliver(event).await;
        }
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            tokio::time::sleep(self.hold_first).await;
        }
        if self
            .fail
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(crate::WebhookError("refused".into()));
        }
        self.recorder.deliver(event).await
    }

    fn target(&self) -> String {
        "test://recorder".into()
    }
}

impl Flaky {
    fn attempts(&self) -> usize {
        self.attempts.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Wait until `id`'s item has finished, and its finished webhook is no longer
/// pending.
async fn wait_delivered(storage: &Arc<dyn Storage>, id: &str, limit: Duration) {
    let deadline = Instant::now() + limit;
    loop {
        let task = storage.get_task(id).await.unwrap().unwrap();
        let pending = storage.items_pending_webhook().await.unwrap();
        if task.items[0].state.is_terminal() && !pending.iter().any(|p| p.task_id == id) {
            return;
        }
        assert!(Instant::now() < deadline, "still pending: {pending:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn redelivery_skips_an_item_being_delivered_here() {
    let sink = Arc::new(Flaky {
        hold_first: Duration::from_millis(2500),
        ..Default::default()
    });
    let webhook = "[webhook]\nurl = \"http://127.0.0.1:1\"\nredelivery_secs = 1\n";
    let f = Fixture::with_sink(webhook, sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    // The first delivery takes 2.5 s, through two rounds of redelivery.
    wait_delivered(&storage, &id, Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(sink.recorder.finished(&id), [TaskState::Failed]);
    assert_eq!(sink.attempts(), 1, "delivered again while being delivered");
}

#[tokio::test]
async fn a_restart_delivers_what_the_last_process_had_claimed() {
    let sink = Arc::new(Recorder::default());
    let f = Fixture::with_sink("", sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    // Finished by the last process, which was delivering its webhook (for an
    // hour yet) when it stopped.
    storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let claim = apollo_storage::Delivery::Claim {
        holder: "old/proc",
        target: "test://recorder",
        ttl: Duration::from_secs(3600),
    };
    assert!(
        storage
            .set_item_state("t", 0, ItemState::Completed, None, Fence::Unchecked, claim)
            .await
            .unwrap()
    );
    assert!(
        storage
            .set_task_state("t", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap()
    );

    // One process per SQLite database: its start sends it at once.
    engine.recover().await.unwrap();
    wait_delivered(&storage, "t", Duration::from_secs(5)).await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test]
async fn a_failed_delivery_hands_its_claim_back() {
    let sink = Arc::new(Flaky {
        fail: 3.into(),
        ..Default::default()
    });
    let f = Fixture::with_sink("", sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    // Three attempts, over about 4 s, then the claim is handed back: anyone
    // may take it.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let taken = storage
            .claim_pending_webhooks(
                "other/proc",
                None,
                apollo_storage::ClaimMode::Open,
                Duration::from_secs(60),
                100,
            )
            .await
            .unwrap();
        if taken.iter().any(|p| p.task_id == id) {
            break;
        }
        assert!(Instant::now() < deadline, "the claim wasn't handed back");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sink.attempts(), 3);
    assert!(sink.recorder.finished(&id).is_empty());
}

#[tokio::test]
async fn turning_webhooks_off_settles_this_instances_deliveries() {
    let sink = Arc::new(Flaky {
        fail: 1.into(),
        ..Default::default()
    });
    let f = Fixture::with_sink("", sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    // The first attempt fails; before the next, webhooks are turned off.
    let deadline = Instant::now() + Duration::from_secs(5);
    while sink.attempts() == 0 {
        assert!(Instant::now() < deadline, "never delivered");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    engine.reload(config_in(&f.dir, NSFW), None).await.unwrap();
    // The next attempt finds them off, and marks the item: nothing is kept.
    wait_delivered(&storage, &id, Duration::from_secs(5)).await;
    assert_eq!(sink.attempts(), 1);
}

#[tokio::test]
async fn a_stopping_engine_takes_no_deliveries() {
    let sink = Arc::new(Recorder::default());
    let f = Fixture::with_sink("", sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        storage
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED
            )
            .await
            .unwrap()
    );
    engine.shutdown().await;
    engine.redeliver_pending().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(sink.finished("t").is_empty());
    let pending = storage.items_pending_webhook().await.unwrap();
    assert_eq!(pending.len(), 1, "left pending: {pending:?}");
}

#[tokio::test]
async fn a_restart_sends_every_pending_event() {
    // More than a shared database's batch: SQLite sends them all at once.
    let sink = Arc::new(Recorder::default());
    let f = Fixture::with_sink("", sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    let n = 600;
    for i in 0..n {
        let id = format!("t{i}");
        storage
            .create_task(
                &task(&id, TaskState::Processing, ItemState::Processing, None),
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            storage
                .set_item_state(
                    &id,
                    0,
                    ItemState::Completed,
                    None,
                    Fence::Unchecked,
                    PLANTED
                )
                .await
                .unwrap()
        );
    }
    engine.recover().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !storage.items_pending_webhook().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "still pending after the restart");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sink.finished("t0").len(), 1);
}
