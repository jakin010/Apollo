//! Cancelling tasks run here and by another scheduler on the same database.

use std::sync::Arc;

use apollo_domain::task::{TaskState, WorkClass};
use apollo_storage::Lease;

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, node, plant, processing, stalled, state, tiny,
};
use crate::error::EngineError;
use crate::testing::store::Scratch;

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
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["running"]);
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
        assert_eq!(scheduler.claim_pass().await.unwrap().len(), 2);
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
        // The run's start write waits.
        gate.hold_call("set_task_state");
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["early"]);
        let run = scheduler.run_of("early").expect("the run");
        assert!(!run.started());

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
        assert_eq!(scheduler_b.claim_pass().await.unwrap(), ["elsewhere"]);
        let run = scheduler_b.run_of("elsewhere").expect("B's run");
        processing(inner.as_ref(), "elsewhere").await;

        tasks_a.cancel(&live, "elsewhere").await.unwrap();
        assert!(scheduler_a.run_of("elsewhere").is_none());
        assert!(
            !run.cancel.is_cancelled(),
            "B learns of it only at its renewal"
        );
        scheduler_b.renew().await;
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
async fn a_cancel_before_another_scheduler_claims_the_task_finishes_it_without_running_it() {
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
        assert_eq!(
            state(inner.as_ref(), "unclaimed").await,
            TaskState::Queued,
            "the run finishes it"
        );
        assert_eq!(scheduler_b.claim_pass().await.unwrap(), ["unclaimed"]);
        let task = finished(inner.as_ref(), "unclaimed").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert!(
            inner.results("unclaimed").await.unwrap().is_empty(),
            "the plan ran"
        );
        idle(&scheduler_b).await;
        assert_eq!(scheduler_b.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancel_or_delete_gives_back_the_places_of_a_task_held_here_that_is_not_running() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let lease = Lease::new("submitted", NODE, PROCESS, LONG);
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
            admission.hold(
                id,
                admission.admit_resumed(WorkClass::Interactive, &["vit".to_string()]),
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
