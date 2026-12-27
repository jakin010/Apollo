//! FINISHED webhooks on a drained or draining engine handle: it claims none,
//! hands back what a round was claiming as the drain began, and sends again
//! once undrained.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::TaskState;
use apollo_domain::task::{Input, RunProfile, Task, TaskKind};
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Delivery, Fence, Finished};

use crate::lifecycle::{Engine, Lifecycle};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::{RECORDER_TARGET, Recorder};
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::testing::wait_within;

const TOKEN: &str = "claim-1";
const WEBHOOK: &str = "[webhook]\nurl = \"http://127.0.0.1:1\"\nredelivery_secs = 1\n";

/// How long a test that expects nothing to be sent watches: past two
/// redelivery rounds, or a one-second lease and its settling.
const QUIET: Duration = Duration::from_millis(2500);

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models in `folders`, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// The handle over `config` on `store`, its webhooks to `sink`, in
/// `lifecycle`.
fn engine(
    config: Config, store: Arc<dyn Storage>, sink: &Arc<Recorder>, lifecycle: Lifecycle,
) -> Engine {
    let node = uuid::Uuid::new_v4().to_string();
    Engine::with_lifecycle(
        Arc::new(config),
        store,
        Some(sink.clone()),
        node,
        lifecycle,
        None,
    )
    .unwrap()
}

/// A task `t` the last process finished, its FINISHED event stored as
/// `delivery` says.
async fn finished_before(store: &dyn Storage, delivery: Delivery<'_>) {
    store.put_revision("rev-1", b"{}").await.unwrap();
    let task = Task::new("t", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let lease = PlantedLease::new(TOKEN, "gone-node", "p1", Duration::from_secs(60));
    let input = Input::Text("some text".into());
    store.create_plain(&task, input, Some(&lease)).await;
    let finished = store
        .finish_plain(
            "t",
            TaskState::Completed,
            Some(0),
            Fence::Claim(TOKEN),
            delivery,
        )
        .await;
    assert_eq!(finished, Finished::Written);
}

/// Waits until nobody holds the claim on `t`'s FINISHED event.
async fn claim_handed_back(scratch: &Scratch) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while scratch.outbox_claim("t").await.0.is_some() {
        assert!(Instant::now() < deadline, "the claim wasn't handed back");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_drained_by_hand_sends_no_webhooks_until_undrained() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    finished_before(scratch.store().as_ref(), Delivery::Open { target: None }).await;
    let sink = Arc::new(Recorder::default());
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    assert!(lifecycle.set_drained(true));
    let toml = format!("{CLASSIFY}\n{WEBHOOK}");
    let engine = engine(
        config(&folders, &scratch, &toml),
        scratch.store(),
        &sink,
        lifecycle.clone(),
    );

    // Nothing to wait on when nothing should happen: watch a while.
    engine.recover().await.unwrap();
    tokio::time::sleep(QUIET).await;
    assert_eq!(sink.attempts(), 0, "sent while drained");
    assert_eq!(scratch.outbox_claim("t").await.0, None);
    assert_eq!(scratch.store().count_pending_events().await.unwrap(), 1);

    // Undrained, the next round sends it.
    assert!(lifecycle.set_drained(false));
    engine.inspect().idle().await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_claiming_as_the_drain_begins_hands_its_claims_back() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    finished_before(scratch.store().as_ref(), Delivery::Open { target: None }).await;
    let sink = Arc::new(Recorder::default());
    let (stalled, gate) = Stalled::new(scratch.store());
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let toml = format!("{CLASSIFY}\n{WEBHOOK}");
    let engine = engine(
        config(&folders, &scratch, &toml),
        Arc::new(stalled),
        &sink,
        lifecycle.clone(),
    );

    // The first round claims the event; the drain comes before it hears
    // back.
    gate.shut_after("claim_pending_events", true);
    assert!(
        wait_within(Duration::from_secs(10), || gate.is_shut()).await,
        "no round claimed"
    );
    assert!(scratch.outbox_claim("t").await.0.is_some());
    assert!(lifecycle.drain());
    gate.open();
    claim_handed_back(&scratch).await;

    // Nothing sent, and nobody's: another instance may send it.
    assert_eq!(sink.attempts(), 0);
    assert_eq!(scratch.store().count_pending_events().await.unwrap(), 1);
    drop(engine);
}

/// The handle on a database it shares (a one-second lease), with webhooks
/// to `sink` and no periodic rounds, after a crash left `t`'s FINISHED event
/// claimed, the claim now lapsed: only a settled instance takes it.
async fn after_a_crashed_delivery(
    folders: &TinyFolders, scratch: &Scratch, sink: &Arc<Recorder>,
) -> (Engine, Lifecycle, StallGate) {
    let crashed = Delivery::Claim {
        holder: "gone/proc",
        target: RECORDER_TARGET,
        ttl: Duration::from_millis(1),
    };
    finished_before(scratch.store().as_ref(), crashed).await;
    let mut config = config(folders, scratch, CLASSIFY);
    config.database.lease_secs = 1;
    let (stalled, gate) = Stalled::new_shared(scratch.store());
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = engine(config, Arc::new(stalled), sink, lifecycle.clone());
    (engine, lifecycle, gate)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drain_by_hand_in_the_first_lease_waits_to_send_a_crashs_webhooks() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let sink = Arc::new(Recorder::default());
    let (engine, lifecycle, _gate) = after_a_crashed_delivery(&folders, &scratch, &sink).await;
    // The start's first round isn't settled, so it leaves the crash's
    // claim; drained right after it.
    engine.recover().await.unwrap();
    assert!(lifecycle.set_drained(true));
    tokio::time::sleep(QUIET).await;
    assert_eq!(sink.attempts(), 0, "sent while drained");
    assert_eq!(scratch.store().count_pending_events().await.unwrap(), 1);

    // Undrained, the start's own redelivery sends it.
    assert!(lifecycle.set_drained(false));
    engine.inspect().idle().await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drain_by_hand_during_the_settled_redelivery_waits_for_the_undrain() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let sink = Arc::new(Recorder::default());
    let (engine, lifecycle, gate) = after_a_crashed_delivery(&folders, &scratch, &sink).await;
    engine.recover().await.unwrap();
    // Once settled, the start's redelivery claims the event; the drain comes
    // before it hears back.
    gate.shut_after("claim_pending_events", true);
    assert!(
        wait_within(Duration::from_secs(10), || gate.is_shut()).await,
        "no settled round"
    );
    assert!(lifecycle.set_drained(true));
    gate.open();
    // It hands the claim back and sends nothing...
    claim_handed_back(&scratch).await;
    assert_eq!(sink.attempts(), 0, "sent while drained");
    assert_eq!(scratch.store().count_pending_events().await.unwrap(), 1);

    // ...until undrained.
    assert!(lifecycle.set_drained(false));
    engine.inspect().idle().await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}
