//! A task whose holder was lost: the revision another main runs, the steps it
//! keeps, its one end and FINISHED event, and its place in the line.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskError;
use apollo_domain::slot::Unit;
use apollo_domain::task::{StepResult, StepState, TaskState};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_storage::dto::Update;
use apollo_storage::{Delivery, Fence, Finish, Finished};

use super::fixture::{
    CRASHED, LONG, NODE, OTHER_NODE, crashed, finished, idle, plant, plant_plan, result_states,
    scheduler, settled, shared_store, stalled, tiny, tiny_with_webhooks, until,
};
use crate::scheduler::Scheduler;
use crate::testing::config::GATED;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

/// The tasks `scheduler` takes once it has freed the lapsed ones.
async fn taken_after_lapse(scheduler: &Scheduler) -> Vec<String> {
    scheduler.clean_up_once().await;
    scheduler.pass().await
}

/// `CLASSIFY`'s `vit`, and a second model `extra`, both in `classify`.
const CLASSIFY_AND_EXTRA: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.extra]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "vit" }, { model = "extra" }]
"#;

#[tokio::test]
async fn a_taken_over_task_runs_its_stored_revision_whatever_this_nodes_config_compiles() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The instance that stored it compiled `classify` as `vit` alone;
        // this one compiles it as `vit` and `extra`.
        let (theirs, _their_folders) = tiny("");
        let (ours, folders) = TinyLive::new(CLASSIFY_AND_EXTRA).into_shared();
        assert_eq!(
            ours.catalog
                .plan("classify")
                .unwrap()
                .unwrap()
                .steps()
                .count(),
            2
        );
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &theirs,
            &folders,
            "pinned-rev",
            Some(&crashed()),
            None,
        )
        .await;
        scratch
            .expire_lease("pinned-rev", Duration::from_secs(1))
            .await;
        let scheduler = settled(Arc::clone(&store), &ours, &folders, NODE);

        assert_eq!(taken_after_lapse(&scheduler).await, ["pinned-rev"]);
        let task = finished(store.as_ref(), "pinned-rev").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(
            result_states(store.as_ref(), "pinned-rev").await,
            BTreeMap::from([("vit".to_string(), StepState::Done)])
        );
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_rerun_after_a_lost_lease_keeps_the_finished_steps_and_runs_the_rest() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(GATED).into_shared();
        let (store, _gate) = shared_store(scratch);
        let task = plant_plan(
            store.as_ref(),
            &live,
            &folders,
            "rerun",
            "gated",
            Some(&crashed()),
            None,
        )
        .await;
        // The crashed run finished `first`, with a score under its gate.
        let plan = live.catalog.plan("gated").unwrap().unwrap();
        let first = plan.steps().next().unwrap();
        let mut earlier = StepResult::queued(
            Unit::Part(0),
            first.name.clone(),
            first.model.clone(),
            first.from.clone(),
        );
        earlier.state = StepState::Done;
        earlier.value = Some(Value::Classification(Classification::new(vec![
            Prediction::new(0, "normal", 0.999),
            Prediction::new(1, "nsfw", 0.001),
        ])));
        let update = Update::new(&earlier, None);
        store
            .write_batch(&task.id, Fence::Claim(CRASHED), &[(earlier.slot(), update)])
            .await
            .unwrap();
        scratch.expire_lease("rerun", Duration::from_secs(1)).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

        assert_eq!(taken_after_lapse(&scheduler).await, ["rerun"]);
        let task = finished(store.as_ref(), "rerun").await;
        // Run again, the tiny vit's own `first` would have gated `second`.
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        let results: BTreeMap<String, Update> = store
            .results("rerun")
            .await
            .unwrap()
            .into_iter()
            .map(|(slot, update)| {
                let apollo_domain::slot::Slot::Unit { step, .. } = slot;
                (step.to_string(), update)
            })
            .collect();
        assert_eq!(results["first"].value, earlier.value, "`first` ran again");
        assert_eq!(results["second"].state, StepState::Done);
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_its_old_holder_finishes_after_a_takeover_gets_one_finished_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (old_store, old_gate) = stalled(Arc::clone(&inner), true);
        let (new_store, _new_gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "twice", None, None).await;
        let old = scheduler(old_store, &live, &folders, OTHER_NODE, LONG);
        // The old holder's run stalls at its first write.
        old_gate.hold_call("write_batch");
        assert_eq!(old.pass().await, ["twice"]);
        let old_token = old.run_of("twice").expect("the old run").token.clone();

        // Its lease lapses, and this node takes the task over.
        scratch.expire_lease("twice", Duration::from_secs(1)).await;
        let new = settled(new_store, &live, &folders, NODE);
        assert_eq!(taken_after_lapse(&new).await, ["twice"]);
        let task = finished(inner.as_ref(), "twice").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&new).await;

        // The old run goes on: its writes and its finish land nowhere.
        old_gate.release_call();
        idle(&old).await;
        assert_eq!(old.admission().in_flight(), 0);
        let late = TaskError::internal("finished late");
        assert_eq!(
            inner
                .finish_task(
                    "twice",
                    Fence::Claim(&old_token),
                    Delivery::Open { target: None },
                    &Finish {
                        error: Some(late.clone()),
                        threshold_version: Some(0),
                        ..Finish::new(TaskState::Failed)
                    }
                )
                .await
                .unwrap(),
            Finished::NotHeld
        );
        let task = inner.get_task("twice").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed);
        let events: Vec<_> = inner
            .pending_events()
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.task_id == "twice")
            .collect();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].state, TaskState::Completed);
    })
    .await;
}

/// Which of the two is written first.
#[derive(Debug, Clone, Copy)]
enum First {
    Finish,
    Lapse,
}

#[tokio::test]
async fn a_finish_together_with_the_lapse_of_its_claim_leaves_one_finish() {
    for first in [First::Finish, First::Lapse] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{first:?} on {}", scratch.name());
            let (live, folders) = tiny_with_webhooks();
            let inner = scratch.store();
            let (holders_store, holders) = stalled(Arc::clone(&inner), true);
            let (freeing_store, freeing) = stalled(Arc::clone(&inner), true);
            plant(inner.as_ref(), &live, &folders, "both", None, None).await;
            let holder = scheduler(holders_store, &live, &folders, OTHER_NODE, LONG);
            // The end of the run is on its way when the claim lapses.
            holders.hold_call("finish_task");
            assert_eq!(holder.pass().await, ["both"], "{case}");
            let run = holder.run_of("both").expect("the run");
            assert!(until(LONG, || run.ending()).await, "{case}");
            scratch.expire_lease("both", Duration::from_secs(1)).await;
            let other = settled(freeing_store, &live, &folders, NODE);

            match first {
                First::Finish => {
                    // The clean-up has read the lapse, and frees it too late.
                    freeing.hold_call("free");
                    let clean_up = tokio::spawn({
                        let other = other.clone();
                        async move { other.clean_up_once().await }
                    });
                    assert!(
                        until(LONG, || freeing
                            .lines()
                            .iter()
                            .any(|l| l.starts_with("free")))
                        .await,
                        "{case}"
                    );
                    holders.release_call();
                    idle(&holder).await;
                    freeing.release_call();
                    clean_up.await.unwrap();
                    assert!(other.pass().await.is_empty(), "{case}");
                }
                First::Lapse => {
                    other.clean_up_once().await;
                    holders.release_call();
                    idle(&holder).await;
                    let task = inner.get_task("both").await.unwrap().unwrap();
                    assert_eq!(task.state, TaskState::Queued, "{case}");
                    assert_eq!(inner.count_pending_events().await.unwrap(), 0, "{case}");
                    assert_eq!(other.pass().await, ["both"], "{case}");
                }
            }
            let task = finished(inner.as_ref(), "both").await;
            assert_eq!(task.state, TaskState::Completed, "{case}");
            idle(&other).await;
            assert_eq!(inner.count_pending_events().await.unwrap(), 1, "{case}");
            assert_eq!(holder.admission().in_flight(), 0, "{case}");
        })
        .await;
    }
}

#[tokio::test]
async fn a_crash_frees_the_task_after_its_claim_and_before_newer_work() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        // By their ids: the crashed one is the oldest.
        let lease = crashed();
        plant(
            store.as_ref(),
            &live,
            &folders,
            "a-crashed",
            Some(&lease),
            None,
        )
        .await;
        plant(store.as_ref(), &live, &folders, "b-newer", None, None).await;
        let scheduler =
            settled(Arc::clone(&store), &live, &folders, NODE).with_max_concurrent(1, 1);

        // While its claim lasts nobody gets it.
        scheduler.clean_up_once().await;
        let task = store.get_task("a-crashed").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Processing, "{}", scratch.name());

        scratch
            .expire_lease("a-crashed", Duration::from_secs(1))
            .await;
        assert_eq!(
            taken_after_lapse(&scheduler).await,
            ["a-crashed"],
            "{}",
            scratch.name()
        );
        assert_eq!(scratch.attempts("a-crashed").await, 1);
        finished(store.as_ref(), "a-crashed").await;
        idle(&scheduler).await;
        assert_eq!(scheduler.pass().await, ["b-newer"]);
        idle(&scheduler).await;
    })
    .await;
}
