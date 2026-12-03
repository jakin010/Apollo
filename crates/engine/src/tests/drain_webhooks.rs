use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{ItemState, TaskState};
use apollo_storage::{Fence, Storage};

use crate::Engine;
use crate::testing::{Fixture, NSFW, PLANTED, Recorder, config_in, task, wait_within};

#[tokio::test]
async fn a_drained_engine_redelivers_no_webhooks_until_undrained() {
    let sink = Arc::new(Recorder::default());
    let f = Fixture::with_sink("", sink.clone()).await;
    let (engine, sqlite) = (f.engine, f.storage);
    // A finished item whose webhook is still to send.
    sqlite
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        sqlite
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

    assert!(engine.lifecycle().set_drained(true));
    assert!(!engine.redeliver_pending().await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(sink.finished("t").is_empty());
    assert_eq!(sqlite.items_pending_webhook().await.unwrap().len(), 1);

    // Undrained, the next pass sends it.
    assert!(engine.lifecycle().set_drained(false));
    engine.redeliver_pending().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sqlite.items_pending_webhook().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "still pending after the undrain");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sink.finished("t").len(), 1);
}

#[tokio::test]
async fn a_draining_engine_redelivers_no_webhooks() {
    let sink = Arc::new(Recorder::default());
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (stalled, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink.clone())).unwrap();
    // A finished item whose webhook is still to send.
    sqlite
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        sqlite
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

    // A pass claiming deliveries as the drain begins gives them back.
    gate.shut();
    let pass = tokio::spawn({
        let engine = engine.clone();
        async move { engine.redeliver_pending().await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(engine.lifecycle().drain());
    gate.open();
    assert!(!pass.await.unwrap());
    // And later passes claim nothing.
    assert!(!engine.redeliver_pending().await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(sink.finished("t").is_empty());

    // Still to send, and nobody's: another instance may send it.
    let open = sqlite
        .claim_pending_webhooks(
            "other/p",
            None,
            apollo_storage::ClaimMode::Open,
            Duration::from_secs(60),
            10,
        )
        .await
        .unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
}

/// An engine sharing its database (a one-second lease), with webhooks to
/// `sink` and no periodic redelivery, and a finished webhook whose delivery
/// a crash left claimed, now lapsed: only a settled instance takes it.
async fn crashed_delivery_engine(
    sink: Arc<Recorder>,
) -> (
    Engine,
    Arc<dyn Storage>,
    crate::testing::StallGate,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_in(&dir, NSFW);
    config.database.lease_secs = 1;
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    sqlite
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let crashed = apollo_storage::Delivery::Claim {
        holder: "gone/proc",
        target: "test://recorder",
        ttl: Duration::from_millis(1),
    };
    assert!(
        sqlite
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                crashed
            )
            .await
            .unwrap()
    );
    assert!(
        sqlite
            .set_task_state("t", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap()
    );
    let (stalled, gate) = crate::testing::Stalled::new_shared(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink)).unwrap();
    (engine, sqlite, gate, dir)
}

/// Wait until no webhook is pending.
async fn wait_none_pending(storage: &Arc<dyn Storage>, limit: Duration) {
    let deadline = Instant::now() + limit;
    while !storage.items_pending_webhook().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "still pending");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_drain_by_hand_in_the_first_lease_waits_to_send_a_crashs_webhooks() {
    let sink = Arc::new(Recorder::default());
    let (engine, sqlite, _gate, _dir) = crashed_delivery_engine(sink.clone()).await;
    // The start's first pass isn't settled, so it leaves the crash's claim;
    // drained right after it.
    engine.recover().await.unwrap();
    assert!(engine.lifecycle().set_drained(true));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(sink.finished("t").is_empty(), "sent while drained");
    assert_eq!(sqlite.items_pending_webhook().await.unwrap().len(), 1);

    // Undrained, the start's own loop sends it.
    assert!(engine.lifecycle().set_drained(false));
    wait_none_pending(&sqlite, Duration::from_secs(3)).await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test]
async fn a_drain_by_hand_during_the_settled_redelivery_waits_for_the_undrain() {
    let sink = Arc::new(Recorder::default());
    let (engine, sqlite, gate, _dir) = crashed_delivery_engine(sink.clone()).await;
    engine.recover().await.unwrap();
    // Once settled, the start's loop claims the delivery; the drain comes
    // before it hears back.
    gate.shut_after("claim_pending_webhooks", true);
    assert!(
        wait_within(Duration::from_secs(3), || gate.is_shut()).await,
        "no settled pass"
    );
    assert!(engine.lifecycle().set_drained(true));
    gate.open();
    // It hands the claim back and sends nothing...
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(sink.finished("t").is_empty(), "sent while drained");
    assert_eq!(sqlite.items_pending_webhook().await.unwrap().len(), 1);

    // ...until undrained.
    assert!(engine.lifecycle().set_drained(false));
    wait_none_pending(&sqlite, Duration::from_secs(3)).await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}
