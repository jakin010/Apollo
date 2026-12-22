//! Taking over tasks whose lease lapsed: when a pass may, the revision a
//! taken-over task runs, the steps it keeps, its one FINISHED event, and the
//! tasks a takeover can only fail.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::slot::Unit;
use apollo_domain::task::{StepResult, StepState, TaskState, WorkClass};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{ErrorKind, TaskError};
use apollo_storage::dto::{PendingEvent, Update};
use apollo_storage::store::Storage;
use apollo_storage::{ClaimMode, Delivery, Fence, Finish, Finished, Lease};

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, plant, plant_plan, result_states, scheduler,
    shared_store, stalled, tiny, tiny_with_webhooks, until,
};
use crate::live::Live;
use crate::scheduler::Scheduler;
use crate::testing::config::GATED;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::plant_judge;
use crate::testing::store::Scratch;

/// The claim of an instance that crashed while running the task.
const CRASHED: &str = "crashed";

/// Another node's process that held its tasks and stopped renewing them.
fn crashed() -> Lease<'static> {
    Lease::new(CRASHED, OTHER_NODE, "process-0", LONG)
}

/// The pin's grace of a scheduler with a [`LONG`] lease, and a minute.
const PAST_THE_GRACE: Duration = Duration::from_secs(60 * 10 + 60);

/// A scheduler for `node` that has been in touch with the database for a
/// whole lease: its passes take lapsed leases over.
fn settled(
    store: Arc<dyn Storage>, live: &Arc<Live>, folders: &TinyFolders, node: &str,
) -> Scheduler {
    let scheduler = scheduler(store, live, folders, node, LONG);
    scheduler.connected_since(Instant::now() - LONG);
    assert!(scheduler.settled());
    scheduler
}

#[tokio::test]
async fn a_lapsed_lease_is_taken_over_only_once_this_node_is_settled_and_counts_an_attempt() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "lapsed",
            Some(&crashed()),
            None,
        )
        .await;
        scratch.expire_lease("lapsed", Duration::from_secs(1)).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        // In touch with the database for less than a lease: the lease may
        // have lapsed only because the database was out of reach.
        assert!(!scheduler.settled());
        assert!(
            scheduler.claim_pass().await.unwrap().is_empty(),
            "{}",
            scratch.name()
        );
        assert!(!scheduler.settled(), "a pass only starts the record");
        assert_eq!(
            scratch.lease("lapsed").await.0.as_deref(),
            Some("node-b/process-0")
        );

        scheduler.connected_since(Instant::now() - LONG);
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["lapsed"]);
        assert_eq!(
            scheduler.admission().in_flight(),
            1,
            "a place on the new holder"
        );
        let task = finished(store.as_ref(), "lapsed").await;
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(
            scratch.lease("lapsed").await.0.as_deref(),
            Some("node-a/process-1")
        );
        assert_eq!(scratch.attempts("lapsed").await, 1, "a crash counts");
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_read_that_times_out_unsettles_this_node() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let (store, gate) = stalled(scratch.store(), true);
    let ttl = Duration::from_secs(1);
    let scheduler = scheduler(store, &live, &folders, NODE, ttl);
    scheduler.connected_since(Instant::now() - ttl);
    assert!(scheduler.settled());

    // A read waits a lease at most.
    gate.shut();
    let started = Instant::now();
    assert!(scheduler.claim_pass().await.is_err());
    assert!(started.elapsed() >= ttl && started.elapsed() < ttl * 3);
    assert!(!scheduler.settled());

    // A read that answers starts the record anew.
    gate.open();
    assert!(scheduler.claim_pass().await.unwrap().is_empty());
    assert!(!scheduler.settled());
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

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["pinned-rev"]);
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

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["rerun"]);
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
        assert_eq!(old.claim_pass().await.unwrap(), ["twice"]);
        let old_token = old.run_of("twice").expect("the old run").token.clone();
        let processing =
            async || inner.get_task("twice").await.unwrap().unwrap().state == TaskState::Processing;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !processing().await {
            assert!(Instant::now() < deadline, "the old run never started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Its lease lapses, and this node takes the task over.
        scratch.expire_lease("twice", Duration::from_secs(1)).await;
        let new = settled(new_store, &live, &folders, NODE);
        assert_eq!(new.claim_pass().await.unwrap(), ["twice"]);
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

#[tokio::test]
async fn a_task_pinned_to_a_node_gone_past_the_grace_is_failed_by_a_takeover() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "orphan",
            Some(&crashed()),
            Some(OTHER_NODE),
        )
        .await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

        // Within the grace its node may come back for it.
        scratch.expire_lease("orphan", Duration::from_secs(1)).await;
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert!(!store.get_task("orphan").await.unwrap().unwrap().state.is_terminal());

        scratch.expire_lease("orphan", PAST_THE_GRACE).await;
        assert!(
            scheduler.claim_pass().await.unwrap().is_empty(),
            "failed, not run"
        );
        let task = store.get_task("orphan").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        let error = task.error.expect("the task's error");
        assert_eq!(error.kind, ErrorKind::Fetch);
        assert_eq!(
            error.message,
            "the input was uploaded to node node-b, which stopped before finishing the task; submit it again"
        );
        assert!(result_states(store.as_ref(), "orphan").await.is_empty());
        assert!(scheduler.runs().is_empty());
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_task_that_crashed_its_holders_too_often_is_failed_as_poison() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "poison",
            Some(&crashed()),
            None,
        )
        .await;
        // Three holders crashed after claiming it.
        let grace = Duration::from_secs(600);
        for n in 1..=3 {
            let token = format!("crash-{n}");
            let lease = Lease::new(&token, OTHER_NODE, PROCESS, LONG);
            store
                .claim_task("poison", &lease, ClaimMode::Force, grace)
                .await
                .unwrap()
                .unwrap();
        }
        assert_eq!(scratch.attempts("poison").await, 3);
        scratch.expire_lease("poison", Duration::from_secs(1)).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        let task = store.get_task("poison").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        let error = task.error.expect("the task's error");
        assert_eq!(error.kind, ErrorKind::Internal);
        assert_eq!(error.message, "task interrupted by 3 crashes; giving up");
        assert_eq!(scratch.attempts("poison").await, 4);
        assert!(result_states(store.as_ref(), "poison").await.is_empty());
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_task_taken_over_finishes_cancelled_however_often_it_crashed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "stop",
            Some(&crashed()),
            None,
        )
        .await;
        let grace = Duration::from_secs(600);
        for n in 1..=3 {
            let token = format!("crash-{n}");
            let lease = Lease::new(&token, OTHER_NODE, PROCESS, LONG);
            store
                .claim_task("stop", &lease, ClaimMode::Force, grace)
                .await
                .unwrap()
                .unwrap();
        }
        assert!(store.request_cancel("stop").await.unwrap());
        scratch.expire_lease("stop", Duration::from_secs(1)).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["stop"]);
        let task = finished(store.as_ref(), "stop").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

/// A config whose `classify` runs `other`, and that has no `vit`.
const WITHOUT_VIT: &str = r#"
    [models.other]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "other" }]
"#;

#[tokio::test]
async fn a_task_needing_a_model_this_node_lacks_is_left_to_others_until_nobody_held_it_past_the_grace()
 {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (theirs, _their_folders) = tiny("");
        let (ours, folders) = TinyLive::new(WITHOUT_VIT).into_shared();
        let (store, _gate) = shared_store(scratch);
        plant(store.as_ref(), &theirs, &folders, "needs-vit", Some(&crashed()), None).await;
        scratch
            .expire_lease("needs-vit", Duration::from_secs(1))
            .await;
        let scheduler = settled(Arc::clone(&store), &ours, &folders, NODE);

        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(
            scratch.lease("needs-vit").await.0.as_deref(),
            Some("node-b/process-0"),
            "claimed by a node that can't run it"
        );
        assert_eq!(scheduler.admission().in_flight(), 0);
        assert_eq!(scheduler.unrunnable_tasks(), ["needs-vit"]);

        // Nobody has held it past the grace: nobody that looked could run
        // it. Left out of this node's passes for a while, it is failed by
        // the next node that looks.
        scratch.expire_lease("needs-vit", PAST_THE_GRACE).await;
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert!(!store.get_task("needs-vit").await.unwrap().unwrap().state.is_terminal());
        let next = settled(Arc::clone(&store), &ours, &folders, NODE);
        assert!(next.claim_pass().await.unwrap().is_empty());
        let task = store.get_task("needs-vit").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        let error = task.error.expect("the task's error");
        assert_eq!(error.kind, ErrorKind::ModelUnavailable);
        assert_eq!(
            error.message,
            "no instance sharing the database can run the task: model `vit` is not configured on this one"
        );
        assert_eq!(next.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_task_this_node_found_it_cannot_run_ends_cancelled_at_its_next_pass() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (theirs, _their_folders) = tiny("");
        let (ours, folders) = TinyLive::new(WITHOUT_VIT).into_shared();
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &theirs,
            &folders,
            "needs-vit",
            Some(&crashed()),
            None,
        )
        .await;
        scratch
            .expire_lease("needs-vit", Duration::from_secs(1))
            .await;
        let scheduler = settled(Arc::clone(&store), &ours, &folders, NODE);
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(scheduler.unrunnable_tasks(), ["needs-vit"]);

        assert!(store.request_cancel("needs-vit").await.unwrap());
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["needs-vit"]);
        let task = finished(store.as_ref(), "needs-vit").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_missing_model_already_ran_is_taken_over() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // Their `classify` ran `vit`, which finished; ours has no `vit`.
        let (theirs, _their_folders) = tiny("");
        let (ours, folders) = TinyLive::new(WITHOUT_VIT).into_shared();
        let (store, _gate) = shared_store(scratch);
        let task = plant(
            store.as_ref(),
            &theirs,
            &folders,
            "ran",
            Some(&crashed()),
            None,
        )
        .await;
        let plan = theirs.catalog.plan("classify").unwrap().unwrap();
        let vit = plan.steps().next().unwrap();
        let mut done = StepResult::queued(
            Unit::Part(0),
            vit.name.clone(),
            vit.model.clone(),
            vit.from.clone(),
        );
        done.state = StepState::Done;
        done.value = Some(Value::Classification(Classification::new(vec![
            Prediction::new(0, "normal", 0.9),
        ])));
        let update = Update::new(&done, None);
        store
            .write_batch(&task.id, Fence::Claim(CRASHED), &[(done.slot(), update)])
            .await
            .unwrap();
        scratch.expire_lease("ran", Duration::from_secs(1)).await;
        let scheduler = settled(Arc::clone(&store), &ours, &folders, NODE);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["ran"]);
        let task = finished(store.as_ref(), "ran").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&scheduler).await;
    })
    .await;
}

/// The task `id` failed as one of the judge `gone`, which no instance has.
async fn failed_without_its_judge(store: &dyn Storage, id: &str) {
    let task = store.get_task(id).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(
        task.error,
        Some(TaskError::new(
            ErrorKind::ModelUnavailable,
            "judge `gone` is not configured on any instance sharing the database"
        ))
    );
    assert_eq!(task.threshold_version, None);
    assert_eq!(
        store.pending_events().await.unwrap(),
        [PendingEvent {
            task_id: id.into(),
            state: TaskState::Failed,
        }]
    );
}

#[tokio::test]
async fn a_task_whose_judge_no_instance_has_waits_out_the_grace_and_fails_naming_the_judge() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let (store, gate) = shared_store(scratch);
        plant_judge(
            store.as_ref(),
            "judged",
            Some("gone"),
            "policy-1",
            Some(&crashed()),
        )
        .await;
        scratch.expire_lease("judged", Duration::from_secs(1)).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        // A pass that read the policy as a plan would wait here for good.
        gate.hold_call("revision");
        let pass = async || {
            tokio::time::timeout(Duration::from_secs(30), scheduler.claim_pass())
                .await
                .expect("the pass read the judge task's revision")
                .unwrap()
        };

        assert!(pass().await.is_empty());
        let task = store.get_task("judged").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", scratch.name());
        assert_eq!(scratch.attempts("judged").await, 0);
        assert_eq!(
            scratch.lease("judged").await.0.as_deref(),
            Some("node-b/process-0")
        );

        scratch.expire_lease("judged", PAST_THE_GRACE).await;
        assert!(pass().await.is_empty(), "failed, not run");
        failed_without_its_judge(store.as_ref(), "judged").await;
        assert!(scheduler.runs().is_empty());
        assert_eq!(scheduler.admission().in_flight(), 0);

        assert!(pass().await.is_empty());
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_restart_fails_a_task_whose_judge_is_gone_at_once() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny_with_webhooks();
    let (store, gate) = stalled(scratch.store(), false);
    // Its lease has not even lapsed.
    plant_judge(
        store.as_ref(),
        "judged",
        Some("gone"),
        "policy-1",
        Some(&crashed()),
    )
    .await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    gate.hold_call("revision");

    let pass = tokio::time::timeout(Duration::from_secs(30), scheduler.claim_pass()).await;
    assert!(pass.expect("read the revision").unwrap().is_empty());
    failed_without_its_judge(store.as_ref(), "judged").await;
    assert_eq!(scheduler.admission().in_flight(), 0);
}

#[tokio::test]
async fn a_judge_task_whose_cancel_was_requested_finishes_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let (store, gate) = shared_store(scratch);
        plant_judge(
            store.as_ref(),
            "judged",
            Some("gone"),
            "policy-1",
            Some(&crashed()),
        )
        .await;
        scratch.expire_lease("judged", Duration::from_secs(1)).await;
        assert!(store.request_cancel("judged").await.unwrap());
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        gate.hold_call("revision");

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["judged"]);
        let task = finished(store.as_ref(), "judged").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert_eq!(task.error, None);
        assert_eq!(task.threshold_version, None);
        idle(&scheduler).await;
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_judge_task_that_names_no_judge_is_failed_rather_than_left_forever() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    plant_judge(store.as_ref(), "nameless", None, "policy-1", None).await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

    assert_eq!(scheduler.claim_pass().await.unwrap(), ["nameless"]);
    let task = finished(store.as_ref(), "nameless").await;
    assert_eq!(task.state, TaskState::Failed);
    let error = task.error.expect("the task's error");
    assert_eq!(error.kind, ErrorKind::Internal);
    assert!(error.message.contains("`nameless`"), "{}", error.message);
    idle(&scheduler).await;
}

#[tokio::test]
async fn a_judge_task_that_reaches_its_run_fails_there_and_gives_its_slot_back() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny_with_webhooks();
    let store = scratch.store();
    let ours = Lease::new("submitted", NODE, PROCESS, LONG);
    plant_judge(
        store.as_ref(),
        "judged",
        Some("gone"),
        "policy-1",
        Some(&ours),
    )
    .await;
    let scheduler =
        scheduler(Arc::clone(&store), &live, &folders, NODE, LONG).with_max_concurrent(1);

    let registered = scheduler.register("judged", ours.token.into(), Instant::now(), false);
    scheduler.spawn_run(registered).await.unwrap();
    failed_without_its_judge(store.as_ref(), "judged").await;
    assert_eq!(scheduler.run_slots().snapshot(), (1, 0, 0));
}

#[tokio::test]
async fn a_takeover_waits_for_room_for_new_work_unless_the_input_is_local_here() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1");
    let (store, _gate) = shared_store(&scratch);
    // A pass that finds no room for new work ends there: candidates come
    // oldest first, then by id.
    let ours = Lease::new(CRASHED, NODE, "process-0", LONG);
    plant(
        store.as_ref(),
        &live,
        &folders,
        "a-local",
        Some(&ours),
        Some(NODE),
    )
    .await;
    plant(
        store.as_ref(),
        &live,
        &folders,
        "b-elsewhere",
        Some(&crashed()),
        None,
    )
    .await;
    scratch
        .expire_lease("b-elsewhere", Duration::from_secs(1))
        .await;
    scratch
        .expire_lease("a-local", Duration::from_secs(1))
        .await;
    let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
    let admission = scheduler.admission().clone();
    let busy = admission
        .admit(&live, WorkClass::Interactive, &["vit".to_string()])
        .unwrap();
    admission.hold("busy", busy);

    // Its own upload was admitted here before; another's waits for room.
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["a-local"]);
    assert_eq!(
        scratch.lease("b-elsewhere").await.0.as_deref(),
        Some("node-b/process-0")
    );
    finished(store.as_ref(), "a-local").await;
    idle(&scheduler).await;

    assert!(admission.release("busy"));
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["b-elsewhere"]);
    finished(store.as_ref(), "b-elsewhere").await;
    idle(&scheduler).await;
    assert_eq!(admission.in_flight(), 0);
}

#[tokio::test]
async fn a_restart_takes_over_every_unfinished_task_whatever_its_pin_or_models() {
    // One process's SQLite file: no grace, no settling, no limits.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    plant(
        store.as_ref(),
        &live,
        &folders,
        "mine",
        Some(&Lease::new(CRASHED, NODE, "process-0", LONG)),
        Some(NODE),
    )
    .await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    assert!(!scheduler.settled());
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["mine"]);
    assert!(until(Duration::from_secs(30), || scheduler.runs().is_empty()).await);
    let task = finished(store.as_ref(), "mine").await;
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(scratch.attempts("mine").await, 1);
}
