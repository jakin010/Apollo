//! The start: what a crash left held is freed on SQLite and waits for its lapse
//! on SurrealDB, the FINISHED events it stranded are sent, and a stop during it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::task::{StepState, TaskState};
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Delivery, Fence, Finished};

use super::fixture::{
    LONG, NODE, finished, hold, idle, plant, result_states, scheduler, shared_store, stalled,
    take_over, tiny, tiny_with_webhooks, until,
};
use crate::lifecycle::{HAND_BACK_LIMIT, Lifecycle};
use crate::metrics::Metrics;
use crate::scheduler::Scheduler;
use crate::testing::fail_finish::FailFinish;
use crate::testing::recorder::{RECORDER_TARGET, Recorder};
use crate::testing::store::Scratch;
use crate::webhook::OutboxDelivery;

/// The claim of this node's process before a crash.
fn crashed() -> PlantedLease<'static> {
    PlantedLease::new("crashed", NODE, "process-0", LONG)
}

#[tokio::test]
async fn a_restart_on_sqlite_frees_its_claims_at_once() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1");
    let store = scratch.store();
    plant(
        store.as_ref(),
        &live,
        &folders,
        "crashed",
        Some(&crashed()),
        None,
    )
    .await;
    plant(store.as_ref(), &live, &folders, "queued", None, None).await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

    assert_eq!(scheduler.recover().await.unwrap(), 1);
    assert_eq!(scratch.attempts("crashed").await, 1, "the crash counts");
    for id in ["crashed", "queued"] {
        let task = finished(store.as_ref(), id).await;
        assert_eq!(task.state, TaskState::Completed, "{id}");
    }
    idle(&scheduler).await;
    assert_eq!(scheduler.admission().in_flight(), 0);
    assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
}

#[tokio::test]
async fn a_third_crash_at_a_restart_on_sqlite_fails_the_task_at_once() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny_with_webhooks();
    let store = scratch.store();
    plant(store.as_ref(), &live, &folders, "poison", None, None).await;
    for attempts in 0..3 {
        let held = hold(store.as_ref(), "poison", "crashed").await;
        assert_eq!(held, Some(attempts));
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        // Drained by hand, it frees what a dead process held and runs nothing.
        scheduler.lifecycle.set_drained(true);
        let freed = scheduler.recover().await.unwrap();
        assert_eq!(freed, usize::from(attempts < 2));
        assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
    }
    let task = store.get_task("poison").await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error, Some(Scheduler::crashes_error()));
    assert_eq!(store.count_pending_events().await.unwrap(), 1);
}

#[tokio::test]
async fn a_cancelled_task_whose_holders_crashed_three_times_ends_cancelled_at_a_restart_on_sqlite()
{
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny_with_webhooks();
    let store = scratch.store();
    plant(store.as_ref(), &live, &folders, "poison", None, None).await;
    for attempts in 0..3 {
        let held = hold(store.as_ref(), "poison", "crashed").await;
        assert_eq!(held, Some(attempts));
        if attempts == 2 {
            assert!(store.request_cancel("poison").await.unwrap().is_stored());
        }
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        // Drained by hand, it frees what a dead process held and runs nothing.
        scheduler.lifecycle.set_drained(true);
        scheduler.recover().await.unwrap();
        assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
    }
    let task = store.get_task("poison").await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(task.error, None);
    assert_eq!(store.count_pending_events().await.unwrap(), 1);
}

#[tokio::test]
async fn a_main_that_changed_its_name_on_sqlite_runs_its_old_uploads() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let old = PlantedLease::new("crashed", "old-name", "process-0", LONG);
    for (id, lease) in [("held", Some(&old)), ("waiting", None)] {
        let pin = Some("old-name");
        plant(store.as_ref(), &live, &folders, id, lease, pin).await;
    }
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    assert_eq!(scheduler.recover().await.unwrap(), 1);
    for id in ["held", "waiting"] {
        let task = finished(store.as_ref(), id).await;
        assert_eq!(task.state, TaskState::Completed, "{id}");
    }
    idle(&scheduler).await;
    assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
}

#[tokio::test]
async fn a_stop_after_a_start_gives_back_what_it_runs() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        // Nobody's, so a start takes it on any database.
        plant(inner.as_ref(), &live, &folders, "resumed", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        let admission = scheduler.admission().clone();

        gate.hold_call("write_batch");
        assert_eq!(scheduler.recover().await.unwrap(), 0, "{}", scratch.name());
        assert!(until(Duration::from_secs(10), || admission.in_flight() == 1).await);
        // The drain waits for it, then the stop gives it back.
        assert!(!scheduler.drain(Some(Duration::from_millis(100))).await);
        assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
        gate.release_call();
        idle(&scheduler).await;
        assert_eq!(admission.in_flight(), 0);
        assert_eq!(scratch.lease("resumed").await.0, None);
    })
    .await;
}

#[tokio::test]
async fn a_start_that_drains_takes_nothing_and_the_crash_counts_once() {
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
        let freed = usize::from(!store.several_mains());
        assert_eq!(scheduler.recover().await.unwrap(), freed);
        assert!(scheduler.runs().is_empty());
        assert_eq!(scheduler.admission().in_flight(), 0);

        // On SurrealDB its claim waits for the lapse.
        if store.several_mains() {
            take_over(scratch, "left").await;
        } else {
            assert_eq!(hold(store.as_ref(), "left", "next").await, Some(1));
        }
        assert_eq!(scratch.attempts("left").await, 1, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_restart_on_surrealdb_waits_for_the_lapse() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        let ttl = Duration::from_millis(600);
        // Its own earlier process held it.
        let crashed = PlantedLease::new("crashed", NODE, "process-0", ttl);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "crashed",
            Some(&crashed),
            None,
        )
        .await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, ttl);

        assert_eq!(scheduler.recover().await.unwrap(), 0, "{}", scratch.name());
        scheduler.clean_up_once().await;
        let held = store.get_task("crashed").await.unwrap().unwrap();
        assert_eq!(held.state, TaskState::Processing);
        assert_eq!(
            scratch.lease("crashed").await.0.as_deref(),
            Some("main:node-a/process-0")
        );

        // Lapsed, and this main was in touch for a whole lease.
        tokio::time::sleep(ttl).await;
        scheduler.contact().connected_since(Instant::now() - ttl);
        scheduler.clean_up_once().await;
        let task = finished(store.as_ref(), "crashed").await;
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(scratch.attempts("crashed").await, 1, "the crash counts");
        idle(&scheduler).await;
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
async fn a_stop_during_a_start_gives_back_the_claim_it_was_making() {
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

    // The claim lands, and its answer is late.
    gate.shut_after("take", true);
    assert_eq!(scheduler.recover().await.unwrap(), 1);
    assert!(
        until(Duration::from_secs(5), || gate.is_shut()).await,
        "never taken"
    );
    assert!(lifecycle.drain());

    // The stop covers the claim it was making.
    lifecycle.stopping();
    gate.open();
    assert!(scheduler.hand_back_within(HAND_BACK_LIMIT).await);
    assert_eq!(scheduler.admission().in_flight(), 0);
    gate.release_call();
    idle(&scheduler).await;
    let attempts = hold(inner.as_ref(), "t", "next").await;
    assert_eq!(attempts, Some(1), "only the crash counts");
}

#[tokio::test]
async fn a_waiting_classify_ends_as_wait_expired_and_keeps_its_finished_steps() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        // Its steps are stored, and its finish fails: it goes back into the
        // line.
        let store = Arc::new(FailFinish::new(Arc::clone(&inner), 3));
        plant(inner.as_ref(), &live, &folders, "late", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        assert_eq!(scheduler.pass().await, ["late"]);
        idle(&scheduler).await;
        let waiting = inner.get_task("late").await.unwrap().unwrap();
        assert_eq!(waiting.state, TaskState::Queued, "{}", scratch.name());

        scratch.pass_deadline("late", Duration::from_secs(1)).await;
        let due = inner.get_task("late").await.unwrap().unwrap();
        scheduler.clean_up_once().await;
        let task = inner.get_task("late").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        assert_eq!(task.error, Some(due.waited_out_error()));
        assert_eq!(scratch.attempts("late").await, 0, "no crash");
        assert_eq!(inner.count_pending_events().await.unwrap(), 1);
        assert_eq!(
            result_states(inner.as_ref(), "late").await,
            [("vit".to_string(), StepState::Done)].into()
        );
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_drain_or_a_stop_ends_the_taking_of_work() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let lifecycle = Lifecycle::new();
    let scheduler_of = || scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

    let draining = scheduler_of().with_lifecycle(lifecycle.clone());
    assert_eq!(draining.recover().await.unwrap(), 0);
    assert!(lifecycle.drain());
    assert!(draining.drain(Some(Duration::from_secs(10))).await);
    // The loops aborted, as when the engine is dropped.
    let aborted = scheduler_of();
    assert_eq!(aborted.recover().await.unwrap(), 0);
    aborted.stop_loops();

    plant(store.as_ref(), &live, &folders, "open", None, None).await;
    // A line looks every second.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let open = store.get_task("open").await.unwrap().unwrap();
    assert_eq!(open.state, TaskState::Queued);
    assert!(draining.hand_back_within(HAND_BACK_LIMIT).await);
}
