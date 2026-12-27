//! Cancelling tasks run here and by another scheduler on the same database,
//! also as their deadline passes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::ErrorKind;
use apollo_domain::place::Place;
use apollo_domain::task::{Task, TaskState, WorkClass};
use apollo_storage::dto::{EndReason, FreeEnd, Freed, PendingEvent};
use apollo_storage::store::Storage;
use apollo_storage::testing::PlantedLease;
use apollo_storage::{Holder, Lease};
use tokio::task::JoinHandle;

use super::super::cancel::TRIES;
use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, node, plant, processing, stalled, state, tiny,
};
use crate::error::EngineError;
use crate::live::Live;
use crate::scheduler::{Scheduler, StopCause};
use crate::tasks::Tasks;
use crate::testing::config::CLASSIFY;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::StallGate;
use crate::testing::store::Scratch;
use crate::testing::until;

const CANCELLED: TaskState = TaskState::Cancelled;

/// [`tiny`] with webhooks on, so a finish leaves its event pending.
fn tiny_with_webhooks() -> (Arc<Live>, TinyFolders) {
    TinyLive::new(CLASSIFY).with_webhooks().into_shared()
}

/// The task `id` once it finished `state` with that one FINISHED event, and
/// `scheduler` gave its places back.
async fn ended_once(
    store: &dyn Storage, scheduler: &Scheduler, id: &str, state: TaskState,
) -> Task {
    let task = finished(store, id).await;
    idle(scheduler).await;
    assert_eq!(task.state, state, "{task:?}");
    assert_eq!(
        store.pending_events().await.unwrap(),
        [PendingEvent {
            task_id: id.to_string(),
            state,
        }]
    );
    assert_eq!(scheduler.admission().in_flight(), 0);
    task
}

#[tokio::test]
async fn a_cancel_of_a_running_task_fires_its_runs_token_and_the_task_ends_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "running", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        // The run's first result write waits.
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["running"]);
        let run = scheduler.run_of("running").expect("the run");
        processing(inner.as_ref(), "running").await;
        assert_eq!(scheduler.admission().in_flight(), 1);

        tasks.cancel(&live, "running").await.unwrap();
        assert!(run.cancel.is_cancelled(), "{}", scratch.name());
        assert!(!run.lost(), "a cancel keeps the claim");
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its places are given back"
        );

        gate.release_call();
        let task = finished(inner.as_ref(), "running").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert_eq!(task.error, None);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
        // Cancelling it again changes nothing.
        tasks.cancel(&live, "running").await.unwrap();
        assert_eq!(state(inner.as_ref(), "running").await, TaskState::Cancelled);
    })
    .await;
}

#[tokio::test]
async fn a_cancel_of_a_finished_or_deleted_task_is_a_no_op_and_of_an_unknown_one_an_error() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "done", None).await;
        plant(store.as_ref(), &live, &folders, "gone", None).await;
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        assert_eq!(scheduler.pass().await.len(), 2);
        let task = finished(store.as_ref(), "done").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&scheduler).await;

        tasks.cancel(&live, "done").await.unwrap();
        let after = store.get_task("done").await.unwrap().unwrap();
        assert_eq!(after.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(after.finished_at, task.finished_at);
        tasks.delete(&live, "gone").await.unwrap();
        tasks.cancel(&live, "gone").await.unwrap();
        assert_eq!(state(store.as_ref(), "gone").await, TaskState::Deleted);

        let unknown = tasks.cancel(&live, "missing").await;
        assert!(
            matches!(unknown, Err(EngineError::UnknownTask(ref id)) if id == "missing"),
            "{unknown:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_cancel_before_the_run_starts_here_finishes_the_task_without_running_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "early", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        // The run's first read waits.
        gate.hold_call("get_task");
        assert_eq!(scheduler.pass().await, ["early"]);
        let run = scheduler.run_of("early").expect("the run");

        tasks.cancel(&live, "early").await.unwrap();
        assert!(run.cancel.is_cancelled(), "{}", scratch.name());
        gate.release_call();
        let task = finished(inner.as_ref(), "early").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert!(
            inner.results("early").await.unwrap().is_empty(),
            "the plan ran"
        );
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_waiting_task_is_cancelled_when_the_call_returns() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        let upload = plant(store.as_ref(), &live, &folders, "queued", None).await;
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        let scheduler = scheduler.with_max_concurrent(1, 1);
        let slots = scheduler.run_slots();
        let busy = slots.taken_for(WorkClass::Interactive);

        tasks.cancel(&live, "queued").await.unwrap();
        let name = scratch.name();
        assert_eq!(state(store.as_ref(), "queued").await, CANCELLED, "{name}");
        let task = ended_once(store.as_ref(), &scheduler, "queued", CANCELLED).await;
        assert_eq!(task.error, None, "{name}");
        assert!(!upload.exists(), "{name}: its upload");
        assert!(store.results("queued").await.unwrap().is_empty());
        assert_eq!(slots.snapshot().both(), (1, 1), "it needs no slot");
        drop(busy);
        assert_eq!(slots.snapshot().both(), (1, 0));

        // Asked again, and cleaned up after, it stays with its one event.
        tasks.cancel(&live, "queued").await.unwrap();
        scheduler.clean_up_once().await;
        ended_once(store.as_ref(), &scheduler, "queued", CANCELLED).await;
    })
    .await;
}

#[tokio::test]
async fn a_cancel_through_another_scheduler_stops_the_run_at_its_next_renewal() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (shared_a, _gate_a) = stalled(Arc::clone(&inner), true);
        let (shared_b, gate_b) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "elsewhere", None).await;
        let (scheduler_a, tasks_a) = node(Arc::clone(&shared_a), shared_a, &live, &folders, NODE);
        let (scheduler_b, _tasks_b) =
            node(shared_b, Arc::clone(&inner), &live, &folders, OTHER_NODE);
        gate_b.hold_call("write_batch");
        assert_eq!(scheduler_b.pass().await, ["elsewhere"]);
        let run = scheduler_b.run_of("elsewhere").expect("B's run");
        processing(inner.as_ref(), "elsewhere").await;

        tasks_a.cancel(&live, "elsewhere").await.unwrap();
        assert!(scheduler_a.run_of("elsewhere").is_none());
        assert!(
            !run.cancel.is_cancelled(),
            "B learns of it only at its renewal"
        );
        scheduler_b.claims().renew().await;
        assert!(run.cancel.is_cancelled(), "{}", scratch.name());
        assert!(!run.lost());

        gate_b.release_call();
        let task = finished(inner.as_ref(), "elsewhere").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler_b).await;
        assert_eq!(scheduler_b.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_task_cancelled_before_another_scheduler_takes_it_ends_at_once_and_never_runs() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (shared_a, _gate_a) = stalled(Arc::clone(&inner), true);
        let (shared_b, _gate_b) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "unclaimed", None).await;
        let (_scheduler_a, tasks_a) = node(Arc::clone(&shared_a), shared_a, &live, &folders, NODE);
        let (scheduler_b, _tasks_b) =
            node(shared_b, Arc::clone(&inner), &live, &folders, OTHER_NODE);

        tasks_a.cancel(&live, "unclaimed").await.unwrap();
        let after = state(inner.as_ref(), "unclaimed").await;
        assert_eq!(after, TaskState::Cancelled, "{}", scratch.name());
        assert!(scheduler_b.pass().await.is_empty());
        assert!(
            inner.results("unclaimed").await.unwrap().is_empty(),
            "the plan ran"
        );
        idle(&scheduler_b).await;
        assert_eq!(scheduler_b.admission().in_flight(), 0);
    })
    .await;
}

/// Two mains on one database with the waiting task `t`. The first is asked to
/// cancel it.
struct TwoMains {
    live: Arc<Live>,
    _folders: TinyFolders,
    store: Arc<dyn Storage>,
    a: Scheduler,
    tasks: Tasks,
    gate_a: StallGate,
    b: Scheduler,
    gate_b: StallGate,
}

impl TwoMains {
    async fn new(scratch: &Scratch) -> Self {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        let (store_a, gate_a) = stalled(Arc::clone(&store), true);
        let (store_b, gate_b) = stalled(Arc::clone(&store), true);
        plant(store.as_ref(), &live, &folders, "t", None).await;
        let (a, tasks) = node(Arc::clone(&store_a), store_a, &live, &folders, NODE);
        let (b, _) = node(Arc::clone(&store_b), store_b, &live, &folders, OTHER_NODE);
        for main in [&a, &b] {
            let long_ago = Instant::now() - Duration::from_secs(3600);
            main.contact().connected_since(long_ago);
        }
        Self {
            live,
            _folders: folders,
            store,
            a,
            tasks,
            gate_a,
            b,
            gate_b,
        }
    }

    fn cancel(&self) -> JoinHandle<Result<(), EngineError>> {
        let (live, tasks) = (Arc::clone(&self.live), self.tasks.clone());
        tokio::spawn(async move { tasks.cancel(&live, "t").await })
    }

    fn b_takes(&self) -> JoinHandle<Vec<String>> {
        let b = self.b.clone();
        tokio::spawn(async move { b.pass().await })
    }

    fn b_cleans_up(&self) -> JoinHandle<()> {
        let b = self.b.clone();
        tokio::spawn(async move { b.clean_up_once().await })
    }

    async fn state(&self) -> TaskState {
        state(self.store.as_ref(), "t").await
    }

    /// B's run of the task, held before its first result, learns of the cancel
    /// at its renewal and ends it.
    async fn b_ends_its_run(&self) {
        assert_eq!(self.state().await, TaskState::Processing);
        let run = self.b.run_of("t").expect("B's run");
        assert!(!run.cancel.is_cancelled(), "B wasn't told yet");
        self.b.claims().renew().await;
        assert!(run.cancel.is_cancelled());
        self.gate_b.release_call();
    }

    /// The task ended cancelled, once, and nothing changes that any more.
    async fn ended(&self) {
        for main in [&self.a, &self.b] {
            ended_once(self.store.as_ref(), main, "t", CANCELLED).await;
        }
        self.b.clean_up_once().await;
        assert!(self.b.pass().await.is_empty());
        ended_once(self.store.as_ref(), &self.b, "t", CANCELLED).await;
    }
}

/// Waits until `call` reached the store behind `gate` `times` times.
async fn reached(gate: &StallGate, call: &str, times: usize) {
    let count = || gate.lines().iter().filter(|line| *line == call).count();
    assert!(
        until(async || count() >= times).await,
        "{call} came {} times, not {times}",
        count()
    );
}

#[tokio::test]
async fn a_cancel_that_meets_a_take_ends_the_task_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // B's take is on its way: the cancel is first, and the take finds
        // nothing.
        let mains = TwoMains::new(scratch).await;
        mains.gate_b.hold_call("take");
        let take = mains.b_takes();
        reached(&mains.gate_b, "take", 1).await;
        mains.cancel().await.unwrap().unwrap();
        assert_eq!(mains.state().await, CANCELLED, "{}", scratch.name());
        mains.gate_b.release_call();
        assert!(take.await.unwrap().is_empty(), "{}", scratch.name());
        mains.ended().await;
    })
    .await;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // B's take has landed, its answer hasn't: B holds the task.
        let mains = TwoMains::new(scratch).await;
        mains.gate_b.hold_call("write_batch");
        mains.gate_b.shut_after("take", true);
        let take = mains.b_takes();
        // Not only stored: opened before it shuts, the gate would stay shut.
        assert!(until(async || mains.gate_b.is_shut()).await);
        mains.cancel().await.unwrap().unwrap();
        assert_eq!(mains.state().await, TaskState::Processing);
        mains.gate_b.open();
        assert_eq!(take.await.unwrap(), ["t"], "{}", scratch.name());
        mains.b_ends_its_run().await;
        mains.ended().await;
    })
    .await;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The cancel is on its way, and B's take is first.
        let mains = TwoMains::new(scratch).await;
        mains.gate_b.hold_call("write_batch");
        mains.gate_a.hold_call("request_cancel");
        let cancel = mains.cancel();
        reached(&mains.gate_a, "request_cancel", 1).await;
        assert_eq!(mains.b_takes().await.unwrap(), ["t"]);
        mains.gate_a.release_call();
        cancel.await.unwrap().unwrap();
        mains.b_ends_its_run().await;
        mains.ended().await;
    })
    .await;
}

#[tokio::test]
async fn a_cancel_that_meets_a_take_of_its_own_main_stops_the_run_as_it_starts() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The take has landed and its answer hasn't: the main doesn't know yet
        // that it holds the task.
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "t", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.shut_after("take", true);
        let taking = scheduler.clone();
        let take = tokio::spawn(async move { taking.pass().await });
        assert!(until(async || gate.is_shut()).await, "the take landed");
        assert_eq!(state(inner.as_ref(), "t").await, TaskState::Processing);
        assert!(scheduler.run_of("t").is_none());

        tasks.cancel(&live, "t").await.unwrap();
        gate.open();
        assert_eq!(take.await.unwrap(), ["t"], "{}", scratch.name());
        // Without a renewal.
        ended_once(inner.as_ref(), &scheduler, "t", CANCELLED).await;
        let results = inner.results("t").await.unwrap();
        assert!(results.is_empty(), "{}: the plan ran", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_cancel_that_meets_another_mains_clean_up_ends_the_task_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The clean-up ends the task between the cancel's two writes.
        let mains = TwoMains::new(scratch).await;
        mains.gate_a.hold_call("take_to_end");
        let cancel = mains.cancel();
        reached(&mains.gate_a, "take_to_end", 1).await;
        assert!(mains.b_takes().await.unwrap().is_empty(), "it is cancelled");
        mains.b_cleans_up().await.unwrap();
        assert_eq!(mains.state().await, CANCELLED, "{}", scratch.name());
        mains.gate_a.release_call();
        cancel.await.unwrap().unwrap();
        mains.ended().await;
    })
    .await;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The clean-up has taken the task and not finished it yet: the call
        // doesn't wait for that.
        let mains = TwoMains::new(scratch).await;
        mains.gate_a.hold_call("take_to_end");
        let cancel = mains.cancel();
        reached(&mains.gate_a, "take_to_end", 1).await;
        mains.gate_b.hold_call("finish_task");
        let clean_up = mains.b_cleans_up();
        reached(&mains.gate_b, "finish_task", 1).await;
        mains.gate_a.release_call();
        cancel.await.unwrap().unwrap();
        assert_eq!(mains.state().await, TaskState::Processing);
        mains.gate_b.release_call();
        clean_up.await.unwrap();
        mains.ended().await;
    })
    .await;
}

/// Asks A for the cancel. `times` times, another main takes the task just
/// before A does, and gives it back just before A asks again.
async fn cancel_while_the_task_moves(mains: &TwoMains, times: usize) {
    let holder = Holder::Main {
        name: "main-c".into(),
        process: "p1".into(),
    };
    let lease = Lease {
        token: "moves",
        holder: &holder,
        ttl: LONG,
    };
    let (store, gate) = (&mains.store, &mains.gate_a);
    gate.hold_call("take_to_end");
    let cancel = mains.cancel();
    for time in 1..=times {
        reached(gate, "take_to_end", time).await;
        gate.hold_also("request_cancel");
        let found = store.cancelled_waiting(None, 9).await.unwrap().tasks;
        let reason = EndReason::Cancelled;
        let taken = store.take_to_end(&found[0], &lease, reason).await.unwrap();
        assert!(taken.is_some(), "time {time}");
        gate.release_only("take_to_end");
        if time < TRIES as usize {
            reached(gate, "request_cancel", time + 1).await;
        } else {
            assert!(until(async || cancel.is_finished()).await);
        }
        let freed = Freed::given_back(Place::Any);
        let end = store.free("t", "moves", &freed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed, "time {time}");
        if time < times {
            gate.hold_also("take_to_end");
        }
        gate.release_only("request_cancel");
    }
    cancel.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_cancel_tries_again_when_the_task_is_back_in_the_line() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mains = TwoMains::new(scratch).await;
        cancel_while_the_task_moves(&mains, 2).await;
        assert_eq!(mains.state().await, CANCELLED, "{}", scratch.name());
        mains.ended().await;
    })
    .await;
}

#[tokio::test]
async fn a_cancel_leaves_a_task_that_moves_a_third_time_to_the_clean_up() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mains = TwoMains::new(scratch).await;
        cancel_while_the_task_moves(&mains, 3).await;
        reached(&mains.gate_a, "request_cancel", 3).await;
        let asked = mains.gate_a.lines();
        let asked = asked.iter().filter(|line| *line == "request_cancel");
        assert_eq!(asked.count(), 3, "{}", scratch.name());
        assert_eq!(mains.state().await, TaskState::Queued);
        mains.b_cleans_up().await.unwrap();
        mains.ended().await;
    })
    .await;
}

#[tokio::test]
async fn a_cancel_whose_main_dies_before_the_finish_is_ended_by_the_clean_up() {
    // A dies before its take, or before its finish. What it had under way
    // reaches the database late.
    for call in ["take_to_end", "finish_task"] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let mains = TwoMains::new(scratch).await;
            mains.gate_a.hold_call(call);
            let cancel = mains.cancel();
            reached(&mains.gate_a, call, 1).await;
            if call == "finish_task" {
                mains.b_cleans_up().await.unwrap();
                assert_eq!(mains.state().await, TaskState::Processing, "A may live");
                scratch.expire_lease("t", Duration::from_secs(1)).await;
            }
            // One pass frees a claim that ran out, the next ends the task.
            for _ in 0..2 {
                mains.b_cleans_up().await.unwrap();
            }
            let name = scratch.name();
            assert_eq!(mains.state().await, CANCELLED, "{name} {call}");
            mains.ended().await;

            mains.gate_a.release_call();
            cancel.await.unwrap().unwrap();
            mains.ended().await;
        })
        .await;
    }
}

#[tokio::test]
async fn a_cancel_or_delete_gives_back_the_places_of_a_task_held_here_that_is_not_running() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let lease = PlantedLease::new("submitted", NODE, PROCESS, LONG);
        for id in ["to-cancel", "to-delete"] {
            plant(store.as_ref(), &live, &folders, id, Some(&lease)).await;
        }
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        let admission = scheduler.admission();
        for id in ["to-cancel", "to-delete"] {
            admission.enter(
                id,
                "claim",
                WorkClass::Interactive,
                None,
                &["vit".to_string()],
            );
        }
        assert_eq!(admission.in_flight(), 2);

        tasks.cancel(&live, "to-cancel").await.unwrap();
        assert_eq!(admission.in_flight(), 1, "{}", scratch.name());
        assert!(!admission.release("to-cancel"), "released already");
        tasks.delete(&live, "to-delete").await.unwrap();
        assert_eq!(admission.in_flight(), 0, "{}", scratch.name());
        assert!(!admission.release("to-delete"), "released already");
    })
    .await;
}

#[tokio::test]
async fn a_task_cancelled_before_its_deadline_passes_ends_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "running", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["running"]);
        let run = scheduler.run_of("running").expect("the run");
        processing(inner.as_ref(), "running").await;

        tasks.cancel(&live, "running").await.unwrap();
        assert!(!run.stop(StopCause::Expired), "the cancel was first");
        gate.release_call();
        let task = ended_once(inner.as_ref(), &scheduler, "running", TaskState::Cancelled).await;
        assert_eq!(task.error, None, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_cancel_stored_between_the_deadlines_stop_and_the_finish_ends_the_task_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "running", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.hold_call("write_batch");
        gate.hold_also("finish_task");
        assert_eq!(scheduler.pass().await, ["running"]);
        let run = scheduler.run_of("running").expect("the run");
        processing(inner.as_ref(), "running").await;
        assert!(run.stop(StopCause::Expired));
        gate.release_only("write_batch");

        tasks.cancel(&live, "running").await.unwrap();
        assert_eq!(run.stop_cause(), Some(StopCause::Expired));
        assert_eq!(
            state(inner.as_ref(), "running").await,
            TaskState::Processing
        );
        gate.release_call();
        let task = ended_once(inner.as_ref(), &scheduler, "running", TaskState::Cancelled).await;
        assert_eq!(task.error, None, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_cancel_after_the_deadlines_failure_is_stored_changes_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "running", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["running"]);
        let run = scheduler.run_of("running").expect("the run");
        processing(inner.as_ref(), "running").await;
        assert!(run.stop(StopCause::Expired));
        gate.release_call();
        let failed = ended_once(inner.as_ref(), &scheduler, "running", TaskState::Failed).await;
        let error = failed.error.as_ref().expect("the deadline's error");
        assert_eq!(error.kind, ErrorKind::WaitExpired, "{}", scratch.name());

        tasks.cancel(&live, "running").await.unwrap();
        let after = ended_once(inner.as_ref(), &scheduler, "running", TaskState::Failed).await;
        assert_eq!(after, failed, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn an_overdue_task_nobody_held_that_is_cancelled_before_its_finish_ends_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "overdue", None).await;
        scratch
            .pass_deadline("overdue", Duration::from_secs(1))
            .await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.hold_call("finish_task");
        let cleaning = scheduler.clone();
        let pass = tokio::spawn(async move { cleaning.clean_up_once().await });
        processing(inner.as_ref(), "overdue").await;

        tasks.cancel(&live, "overdue").await.unwrap();
        gate.release_call();
        pass.await.unwrap();
        let task = ended_once(inner.as_ref(), &scheduler, "overdue", TaskState::Cancelled).await;
        assert_eq!(task.error, None, "{}", scratch.name());
    })
    .await;
}
