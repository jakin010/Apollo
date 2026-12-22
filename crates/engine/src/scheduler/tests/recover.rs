//! Startup recovery: the tasks a crash or stop left resumed, with their
//! places in the admission, the FINISHED events it stranded sent, and a stop
//! during recovery.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::task::{TaskState, WorkClass};
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{ClaimMode, Delivery, Fence, Finished, Lease};

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, plant, scheduler, shared_store, stalled, tiny,
    tiny_with_webhooks, until,
};
use crate::lifecycle::{HAND_BACK_LIMIT, Lifecycle, Phase};
use crate::metrics::Metrics;
use crate::testing::recorder::{RECORDER_TARGET, Recorder};
use crate::testing::store::Scratch;
use crate::webhook::OutboxDelivery;

/// The pin's grace of a [`LONG`] lease.
const GRACE: Duration = Duration::from_secs(600);

/// The claim of this node's process before a crash.
fn crashed() -> Lease<'static> {
    Lease::new("crashed", NODE, "process-0", LONG)
}

#[tokio::test]
async fn recovery_resumes_every_unfinished_task_with_a_resumed_place_held_until_it_ends() {
    // One process's SQLite file: every unfinished task is taken, whatever
    // the limits say.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    plant(
        inner.as_ref(),
        &live,
        &folders,
        "crashed",
        Some(&crashed()),
        None,
    )
    .await;
    plant(inner.as_ref(), &live, &folders, "queued", None, None).await;
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    let admission = scheduler.admission().clone();
    // The one place for new work is taken.
    admission.hold(
        "busy",
        admission
            .admit(&live, WorkClass::Interactive, &["vit".to_string()])
            .unwrap(),
    );

    gate.hold_call("write_batch");
    assert_eq!(scheduler.recover().await.unwrap(), 2);
    assert_eq!(admission.in_flight(), 3, "each resumed task holds a place");
    assert_eq!(admission.taken().models.get("vit"), Some(&3));
    assert_eq!(scratch.attempts("crashed").await, 1, "the crash counts");
    assert_eq!(scratch.attempts("queued").await, 0, "never claimed before");

    gate.release_call();
    for id in ["crashed", "queued"] {
        let task = finished(inner.as_ref(), id).await;
        assert_eq!(task.state, TaskState::Completed, "{id}");
    }
    idle(&scheduler).await;
    assert_eq!(admission.in_flight(), 1, "their places are given back");
    assert!(!admission.release("crashed"));
    assert!(!admission.release("queued"));
    assert!(admission.release("busy"));
}

#[tokio::test]
async fn a_stop_after_recovery_gives_back_every_resumed_place() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        // Nobody's, so a start takes it on any database.
        plant(inner.as_ref(), &live, &folders, "resumed", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        let admission = scheduler.admission().clone();

        gate.hold_call("write_batch");
        assert_eq!(scheduler.recover().await.unwrap(), 1, "{}", scratch.name());
        assert_eq!(admission.in_flight(), 1);
        let run = scheduler.run_of("resumed").unwrap();
        assert!(until(Duration::from_secs(10), || run.started()).await);
        // Begun: the drain waits for it, then the stop hands it back.
        assert!(!scheduler.drain(Some(Duration::from_millis(100))).await);
        assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
        assert_eq!(admission.in_flight(), 0);
        assert!(!admission.release("resumed"), "nothing left held");
        gate.release_call();
        idle(&scheduler).await;
        assert_eq!(scratch.lease("resumed").await.0, None);
    })
    .await;
}

#[tokio::test]
async fn a_drain_before_recovery_takes_nothing_and_leaves_the_crash_to_count() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant(
            store.as_ref(),
            &live,
            &folders,
            "left",
            Some(&crashed()),
            None,
        )
        .await;
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.drain());
        assert_eq!(scheduler.recover().await.unwrap(), 0, "{}", scratch.name());
        assert!(scheduler.runs().is_empty());
        assert_eq!(scheduler.admission().in_flight(), 0);

        // Left as the crash left it: the next taker counts its attempt.
        let next = Lease::new("next", OTHER_NODE, PROCESS, LONG);
        assert_eq!(
            store
                .claim_task("left", &next, ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1)
        );
    })
    .await;
}

#[tokio::test]
async fn on_a_shared_database_recovery_takes_over_lapsed_leases_once_settled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        let ttl = Duration::from_millis(600);
        let theirs = Lease::new("theirs", OTHER_NODE, "process-0", ttl);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "lapsed",
            Some(&theirs),
            None,
        )
        .await;
        scratch.expire_lease("lapsed", Duration::from_secs(1)).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, ttl);

        // Not settled yet: a lease that lapsed may have lapsed for want of
        // the database.
        assert_eq!(scheduler.recover().await.unwrap(), 0, "{}", scratch.name());
        // The takeover loop takes it once this node is settled.
        let task = finished(store.as_ref(), "lapsed").await;
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(
            scratch.lease("lapsed").await.0.as_deref(),
            Some("node-a/process-1")
        );
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
        assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
    })
    .await;
}

#[tokio::test]
async fn recovery_sends_the_finished_events_a_crash_stranded() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        // Finished, its event written, and the node crashed before sending
        // it.
        plant(store.as_ref(), &live, &folders, "stranded", None, None).await;
        assert_eq!(
            store
                .finish_plain(
                    "stranded",
                    TaskState::Completed,
                    Some(0),
                    Fence::Unchecked,
                    Delivery::Open {
                        target: Some(RECORDER_TARGET)
                    }
                )
                .await,
            Finished::Written
        );
        let sink = Arc::new(Recorder::default());
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let outbox = OutboxDelivery::new(
            Arc::clone(&store),
            sink.clone(),
            scheduler.holder(),
            LONG,
            Lifecycle::new(),
            scheduler.contact(),
            Arc::new(Metrics::new()),
        );
        let scheduler = scheduler.with_outbox(outbox);

        assert_eq!(scheduler.recover().await.unwrap(), 0);
        assert!(
            until(Duration::from_secs(10), || !sink
                .finished("stranded")
                .is_empty())
            .await,
            "{}: the event was never sent",
            scratch.name()
        );
        assert_eq!(sink.finished("stranded"), [TaskState::Completed]);
    })
    .await;
}

#[tokio::test]
async fn a_stop_during_recovery_hands_back_the_claim_it_was_making() {
    // One process's SQLite file, where a start takes the crash's claim.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    plant(inner.as_ref(), &live, &folders, "t", Some(&crashed()), None).await;
    let lifecycle = Lifecycle::new();
    let scheduler = scheduler(store, &live, &folders, NODE, LONG).with_lifecycle(lifecycle.clone());
    // Its run would wait at its first write, so the task is unfinished
    // at the hand-back.
    gate.hold_call("write_batch");

    // The claim lands, and its answer is late. Recovery as a start runs
    // it: dropped once a stop is asked for.
    gate.shut_after("claim_task", true);
    let start = tokio::spawn({
        let (scheduler, lifecycle) = (scheduler.clone(), lifecycle.clone());
        async move {
            tokio::select! {
                biased;
                () = lifecycle.reached(Phase::Draining) => None,
                resumed = scheduler.recover() => Some(resumed),
            }
        }
    });
    assert!(
        until(Duration::from_secs(5), || gate.is_shut()).await,
        "never claimed"
    );
    assert!(lifecycle.drain());
    assert!(start.await.unwrap().is_none(), "the stop ends the start");

    // The hand-back covers the claim recovery was making.
    lifecycle.stopping();
    gate.open();
    assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
    assert_eq!(scheduler.admission().in_flight(), 0);
    gate.release_call();
    idle(&scheduler).await;
    let next = Lease::new("next", OTHER_NODE, PROCESS, LONG);
    assert_eq!(
        inner
            .claim_task("t", &next, ClaimMode::Force, GRACE)
            .await
            .unwrap()
            .map(|claim| claim.attempts),
        Some(1),
        "{}: only the crash counts an attempt",
        scratch.name()
    );
}
