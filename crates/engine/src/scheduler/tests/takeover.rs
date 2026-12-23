//! Taking over tasks whose lease lapsed: when a pass may, the revision a
//! taken-over task runs, the steps it keeps, its one FINISHED event, and the
//! tasks a takeover can only fail.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::plan::ValueRef;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Unit;
use apollo_domain::task::WorkClass::{Bulk, Interactive};
use apollo_domain::task::{StepResult, StepState, TaskState, WorkClass};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{ErrorKind, TaskError};
use apollo_policy::OnMissing;
use apollo_storage::dto::{Held, PendingEvent, Update};
use apollo_storage::store::Storage;
use apollo_storage::{Delivery, Fence, Finish, Finished, Lease};

use super::fixture::{
    CRASHED, LONG, NODE, OTHER_NODE, PAST_THE_GRACE, PROCESS, crash_too_often, crashed, fill,
    fill_judge, finished, idle, judged, judging, misses, one_judge_place, one_place_each, plant,
    plant_bulk, plant_lapsed, plant_lapsed_judge, plant_pinned_judge, plant_plan, result_states,
    scheduler, screened_by, settled, shared_store, stalled, tiny, tiny_with_webhooks, until,
    waiting_for_slot, watched_secret,
};
use crate::error::{EngineError, Overload};
use crate::judge::SecretWatch;
use crate::scheduler::claim::{PAGE, PASS_PAGES};
use crate::testing::config::{CLASSIFY, GATED, JUDGED, WITHOUT_VIT};
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{plant_judge, secret};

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
        crash_too_often(store.as_ref(), "poison").await;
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
        crash_too_often(store.as_ref(), "stop").await;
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
        scheduler(Arc::clone(&store), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);

    let registered = scheduler.register("judged", ours.token.into(), Instant::now(), false);
    scheduler.spawn_run(registered).await.unwrap();
    failed_without_its_judge(store.as_ref(), "judged").await;
    assert_eq!(scheduler.run_slots().snapshot().both(), (1, 0, 0));
}

#[tokio::test]
async fn a_takeover_waits_for_room_for_new_work_unless_the_input_is_local_here() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1");
    let (store, _gate) = shared_store(&scratch);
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
async fn full_interactive_work_does_not_hide_a_bulk_task_and_is_asked_for_again_in_the_next_pass() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_place_each(CLASSIFY);
        let (store, _gate) = shared_store(scratch);
        plant_lapsed(scratch, &live, &folders, "a-interactive", Interactive).await;
        plant_lapsed(scratch, &live, &folders, "b-bulk", Bulk).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        let admission = scheduler.admission().clone();
        fill(&admission, &live, &[Interactive]);

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["b-bulk"],
            "{}",
            scratch.name()
        );
        assert_eq!(
            scratch.attempts("a-interactive").await,
            0,
            "claimed without room"
        );
        idle(&scheduler).await;

        assert!(admission.release("interactive"));
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["a-interactive"]);
        idle(&scheduler).await;
        assert_eq!(admission.in_flight(), 0);
        assert_eq!(admission.taken().bulk, 0);
    })
    .await;
}

#[tokio::test]
async fn more_bulk_tasks_than_a_pass_reads_do_not_hide_an_interactive_one() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_place_each(CLASSIFY);
        let (store, _gate) = shared_store(scratch);
        for i in 0..=PAGE * PASS_PAGES {
            let id = format!("a{i:03}");
            plant_lapsed(scratch, &live, &folders, &id, Bulk).await;
        }
        plant_lapsed(scratch, &live, &folders, "interactive", Interactive).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        fill(scheduler.admission(), &live, &[Bulk]);

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["interactive"],
            "{}",
            scratch.name()
        );
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().taken().bulk, 1);
    })
    .await;
}

#[tokio::test]
async fn interactive_tasks_of_a_full_model_do_not_hide_a_bulk_one_when_the_queue_is_full_too() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_place_each(&CLASSIFY.replace(
            "architecture = \"vit\"",
            "architecture = \"vit\"\nmax_pending = 1",
        ));
        let (store, _gate) = shared_store(scratch);
        for i in 0..=PAGE * PASS_PAGES {
            let id = format!("a{i:03}");
            plant_lapsed(scratch, &live, &folders, &id, Interactive).await;
        }
        plant_lapsed(scratch, &live, &folders, "bulk", Bulk).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        let admission = scheduler.admission();
        let vit = ["vit".to_string()];
        let place = admission.admit(&live, Interactive, &vit).unwrap();
        admission.hold("running", place);
        assert!(matches!(
            admission.admit(&live, Interactive, &vit),
            Err(EngineError::Overloaded {
                reason: Overload::Model,
                ..
            })
        ));

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["bulk"],
            "{}",
            scratch.name()
        );
        idle(&scheduler).await;
        assert_eq!(admission.in_flight(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_full_model_leaves_only_its_own_tasks_while_the_queue_has_room() {
    let scratch = Scratch::sqlite().await;
    let config = GATED.replacen(
        "architecture = \"vit\"",
        "architecture = \"vit\"\nmax_pending = 1",
        1,
    );
    let (live, folders) = tiny(&format!("[app]\nmax_pending = 2\n{config}"));
    let (store, _gate) = shared_store(&scratch);
    let lease = crashed();
    plant_plan(
        store.as_ref(),
        &live,
        &folders,
        "a-full-model",
        "gated",
        Some(&lease),
        None,
    )
    .await;
    scratch
        .expire_lease("a-full-model", Duration::from_secs(1))
        .await;
    plant_lapsed(&scratch, &live, &folders, "b-other-model", Interactive).await;
    let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
    let admission = scheduler.admission();
    let place = admission
        .admit(&live, Interactive, &["first".to_string()])
        .unwrap();
    admission.hold("running", place);

    assert_eq!(scheduler.claim_pass().await.unwrap(), ["b-other-model"]);
    idle(&scheduler).await;
}

#[tokio::test]
async fn a_pass_without_room_for_either_class_still_finishes_a_cancelled_task_behind_them() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_place_each(CLASSIFY);
        let (store, _gate) = shared_store(scratch);
        // A full page of both classes, and more pages of them than a pass
        // reads.
        for i in 0..=PAGE * PASS_PAGES / 2 {
            let interactive = format!("a{i:03}-interactive");
            plant_lapsed(scratch, &live, &folders, &interactive, Interactive).await;
            let bulk = format!("a{i:03}-bulk");
            plant_lapsed(scratch, &live, &folders, &bulk, Bulk).await;
        }
        plant_lapsed(scratch, &live, &folders, "cancelled", Interactive).await;
        assert!(store.request_cancel("cancelled").await.unwrap());
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        fill(scheduler.admission(), &live, &[Interactive, Bulk]);

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["cancelled"],
            "{}",
            scratch.name()
        );
        let task = finished(store.as_ref(), "cancelled").await;
        assert_eq!(task.state, TaskState::Cancelled);
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_refusal_for_memory_ends_the_pass() {
    let scratch = Scratch::sqlite().await;
    let mut tiny = TinyLive::new(CLASSIFY);
    tiny.live.max_memory_bytes = Some(1);
    let (live, folders) = tiny.into_shared();
    let (store, _gate) = shared_store(&scratch);
    plant_lapsed(&scratch, &live, &folders, "a-refused", Interactive).await;
    // Finishing it takes no room, so only the end of the pass leaves it.
    plant_lapsed(&scratch, &live, &folders, "b-cancelled", Interactive).await;
    assert!(store.request_cancel("b-cancelled").await.unwrap());
    let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

    assert!(scheduler.claim_pass().await.unwrap().is_empty());
    assert_eq!(scratch.attempts("b-cancelled").await, 0);
    assert_eq!(scheduler.admission().in_flight(), 0);
}

#[tokio::test]
async fn after_a_refusal_the_tasks_of_that_class_on_the_page_are_not_read() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = one_place_each(CLASSIFY);
    let (store, gate) = shared_store(&scratch);
    plant_lapsed(&scratch, &live, &folders, "a-interactive", Interactive).await;
    plant_lapsed(&scratch, &live, &folders, "a-bulk", Bulk).await;
    let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
    fill(scheduler.admission(), &live, &[Interactive, Bulk]);
    let before = gate.calls();
    assert!(scheduler.claim_pass().await.unwrap().is_empty());
    let refusals = gate.calls() - before;

    for i in 0..5 {
        let interactive = format!("b{i}-interactive");
        plant_lapsed(&scratch, &live, &folders, &interactive, Interactive).await;
        plant_lapsed(&scratch, &live, &folders, &format!("b{i}-bulk"), Bulk).await;
    }
    let before = gate.calls();
    assert!(scheduler.claim_pass().await.unwrap().is_empty());
    assert_eq!(
        gate.calls() - before,
        refusals,
        "the page's other tasks were read"
    );
}

#[tokio::test]
async fn after_a_refusal_the_tasks_that_need_no_room_are_still_handled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (theirs, _their_folders) = tiny("");
        let (ours, folders) = one_place_each(WITHOUT_VIT);
        let (store, _gate) = shared_store(scratch);
        let store_ref = store.as_ref();
        let mine = Lease::new(CRASHED, NODE, "process-0", LONG);
        plant_lapsed(scratch, &ours, &folders, "a-refused", Interactive).await;
        plant_lapsed(scratch, &ours, &folders, "b-cancelled", Interactive).await;
        assert!(store.request_cancel("b-cancelled").await.unwrap());
        plant(
            store_ref,
            &ours,
            &folders,
            "c-mine",
            Some(&mine),
            Some(NODE),
        )
        .await;
        scratch.expire_lease("c-mine", Duration::from_secs(1)).await;
        plant(
            store_ref,
            &ours,
            &folders,
            "d-orphan",
            Some(&crashed()),
            Some(OTHER_NODE),
        )
        .await;
        scratch.expire_lease("d-orphan", PAST_THE_GRACE).await;
        plant_lapsed(scratch, &theirs, &folders, "e-needs-vit", Interactive).await;
        scratch.expire_lease("e-needs-vit", PAST_THE_GRACE).await;
        let scheduler = settled(Arc::clone(&store), &ours, &folders, NODE);
        fill(scheduler.admission(), &ours, &[Interactive]);

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["b-cancelled", "c-mine"],
            "{}",
            scratch.name()
        );
        for (id, state) in [
            ("b-cancelled", TaskState::Cancelled),
            ("c-mine", TaskState::Completed),
            ("d-orphan", TaskState::Failed),
            ("e-needs-vit", TaskState::Failed),
        ] {
            assert_eq!(finished(store_ref, id).await.state, state, "{id}");
        }
        assert_eq!(scratch.attempts("a-refused").await, 0);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 1);
    })
    .await;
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

#[tokio::test]
async fn on_sqlite_a_later_pass_waits_for_no_other_instance() {
    // One process's SQLite file: what this node lacks, no other has.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = TinyLive::new(WITHOUT_VIT).with_webhooks().into_shared();
    let (whole, _whole_folders) = tiny("");
    let store = scratch.store();
    // Claimed and handed back a moment ago, by this machine under an earlier
    // name.
    let given_up = async |id: &str| {
        let held = Held {
            task_id: id.to_string(),
            token: CRASHED.to_string(),
        };
        assert_eq!(store.release_claims(&[held]).await.unwrap(), 1);
        // Handed back earlier than now, on the database's clock too.
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let lease = crashed();
    plant_judge(
        store.as_ref(),
        "judged",
        Some("gone"),
        "policy-1",
        Some(&lease),
    )
    .await;
    given_up("judged").await;
    let lacking = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    assert!(lacking.later_pass().await.unwrap().is_empty());
    failed_without_its_judge(store.as_ref(), "judged").await;

    plant(
        store.as_ref(),
        &whole,
        &folders,
        "needs-vit",
        Some(&lease),
        None,
    )
    .await;
    given_up("needs-vit").await;
    assert_eq!(lacking.later_pass().await.unwrap(), ["needs-vit"]);
    let task = finished(store.as_ref(), "needs-vit").await;
    assert_eq!(task.state, TaskState::Failed, "{task:?}");
    idle(&lacking).await;
    assert!(lacking.unrunnable_tasks().is_empty());
    assert_eq!(lacking.admission().in_flight(), 0);

    let pin = Some(OTHER_NODE);
    plant(
        store.as_ref(),
        &whole,
        &folders,
        "renamed",
        Some(&lease),
        pin,
    )
    .await;
    given_up("renamed").await;
    let scheduler = scheduler(Arc::clone(&store), &whole, &folders, NODE, LONG);
    assert_eq!(scheduler.later_pass().await.unwrap(), ["renamed"]);
    let task = finished(store.as_ref(), "renamed").await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    assert_eq!(scratch.attempts("renamed").await, 0);
    idle(&scheduler).await;
}

#[tokio::test]
async fn on_sqlite_a_later_pass_takes_work_only_with_room_for_its_class() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = one_place_each(CLASSIFY);
    let store = scratch.store();
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let admission = scheduler.admission();
    fill(admission, &live, &[WorkClass::Interactive, WorkClass::Bulk]);
    plant(store.as_ref(), &live, &folders, "a-first", None, None).await;
    plant_bulk(store.as_ref(), &live, &folders, "b-bulk", None).await;

    assert!(scheduler.later_pass().await.unwrap().is_empty());
    assert!(admission.release(WorkClass::Bulk.as_str()));
    assert_eq!(scheduler.later_pass().await.unwrap(), ["b-bulk"]);
    finished(store.as_ref(), "b-bulk").await;
    assert!(admission.release(WorkClass::Interactive.as_str()));
    assert_eq!(scheduler.later_pass().await.unwrap(), ["a-first"]);
    finished(store.as_ref(), "a-first").await;
    idle(&scheduler).await;
}

#[tokio::test]
async fn on_sqlite_a_later_pass_leaves_the_rest_of_a_full_class_unread() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = one_place_each(CLASSIFY);
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    fill(scheduler.admission(), &live, &[WorkClass::Interactive]);
    let calls_of_a_pass = async || {
        // Nobody has held them for longer than no grace at all.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let before = gate.calls();
        assert!(scheduler.later_pass().await.unwrap().is_empty());
        gate.calls() - before
    };
    plant(inner.as_ref(), &live, &folders, "a-first", None, None).await;
    let first_only = calls_of_a_pass().await;

    plant(inner.as_ref(), &live, &folders, "b-second", None, None).await;
    let pin = Some(OTHER_NODE);
    plant(inner.as_ref(), &live, &folders, "c-renamed", None, pin).await;
    assert_eq!(calls_of_a_pass().await, first_only);
}

#[tokio::test]
async fn more_tasks_of_a_full_judge_than_a_pass_reads_do_not_hide_an_interactive_one() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_judge_place();
        let (store, _gate) = shared_store(scratch);
        for i in 0..=PAGE * PASS_PAGES {
            let id = format!("a{i:03}");
            plant_lapsed_judge(scratch, &id, "profiles", Duration::from_secs(1)).await;
        }
        plant_lapsed(scratch, &live, &folders, "interactive", Interactive).await;
        let secret = watched_secret(scratch.store(), "1").await;
        let scheduler = judging(settled(store, &live, &folders, NODE), secret);
        fill_judge(scheduler.admission(), &live);

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["interactive"],
            "{}",
            scratch.name()
        );
        idle(&scheduler).await;
        assert_eq!(judged(&scheduler), 1);
    })
    .await;
}

#[tokio::test]
async fn on_sqlite_a_later_pass_looks_behind_the_tasks_of_a_full_judge_and_reads_none_of_them() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = one_judge_place();
    let (store, gate) = stalled(scratch.store(), false);
    let inner = scratch.store();
    let planted = PAGE * PASS_PAGES + 1;
    for i in 0..planted {
        let id = format!("a{i:03}");
        plant_judge(inner.as_ref(), &id, Some("profiles"), "policy-1", None).await;
    }
    plant(inner.as_ref(), &live, &folders, "z-interactive", None, None).await;
    let secret = watched_secret(scratch.store(), "1").await;
    let scheduler = judging(scheduler(store, &live, &folders, NODE, LONG), secret);
    fill_judge(scheduler.admission(), &live);

    let before = gate.calls();
    assert_eq!(scheduler.later_pass().await.unwrap(), ["z-interactive"]);
    idle(&scheduler).await;
    assert!(
        gate.calls() - before < planted,
        "the judge's tasks were read"
    );
    assert_eq!(judged(&scheduler), 1);

    // It takes one as soon as the judge has room.
    assert!(scheduler.admission().release("judge"));
    gate.hold_call("set_task_state");
    assert_eq!(scheduler.later_pass().await.unwrap(), ["a000"]);
    assert_eq!(judged(&scheduler), 1);
    gate.release_call();
    idle(&scheduler).await;
}

#[tokio::test]
async fn a_pass_takes_a_judges_tasks_up_to_its_limit_and_goes_on_with_other_work() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_judge_place();
        let (store, gate) = shared_store(scratch);
        for id in ["a-first", "b-second"] {
            plant_lapsed_judge(scratch, id, "profiles", Duration::from_secs(1)).await;
        }
        plant_lapsed(scratch, &live, &folders, "c-interactive", Interactive).await;
        let secret = watched_secret(scratch.store(), "1").await;
        let scheduler = judging(settled(store, &live, &folders, NODE), secret);
        gate.hold_call("set_task_state");

        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["a-first", "c-interactive"],
            "{}",
            scratch.name()
        );
        assert_eq!(judged(&scheduler), 1);
        assert_eq!(scheduler.admission().taken().bulk, 0);
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(scratch.attempts("b-second").await, 0);

        gate.release_call();
        idle(&scheduler).await;
        assert_eq!(judged(&scheduler), 0);
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["b-second"]);
        idle(&scheduler).await;
    })
    .await;
}

/// `scratch`'s database accepts `secret` from now on, and its `watch` has seen
/// it.
async fn store_accepts(scratch: &Scratch, secret: &SubjectSecret, watch: &SecretWatch) {
    let store = scratch.store();
    store.replace_secret_id(secret.id(), NODE).await.unwrap();
    assert!(watch.refresh().await.unwrap());
}

#[tokio::test]
async fn an_instance_takes_its_judges_task_past_every_limit_after_half_the_grace_and_not_before() {
    // Half the grace is five leases.
    let (before, after) = (LONG * 5 - LONG / 2, LONG * 5 + LONG / 2);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_judge_place();
        let accepted = watched_secret(scratch.store(), "1").await;
        let other = watched_secret(scratch.store(), "2").await;
        assert!(other.1.problem().is_some());
        for (id, secret) in [("full", accepted), ("other-secret", other)] {
            let (key, watch) = secret.clone();
            let (store, gate) = shared_store(scratch);
            let scheduler = judging(settled(store, &live, &folders, NODE), secret);
            fill_judge(scheduler.admission(), &live);
            plant_lapsed_judge(scratch, id, "profiles", before).await;
            assert!(scheduler.claim_pass().await.unwrap().is_empty(), "{id}");
            assert_eq!(scratch.attempts(id).await, 0, "{id}");

            scratch.expire_lease(id, after).await;
            gate.hold_call("set_task_state");
            assert_eq!(
                scheduler.claim_pass().await.unwrap(),
                [id],
                "{}",
                scratch.name()
            );
            assert_eq!(judged(&scheduler), 2, "{id}");
            gate.release_call();
            if watch.problem().is_some() {
                // Taken, it waits for its secret.
                store_accepts(scratch, &key, &watch).await;
            }
            idle(&scheduler).await;
            assert_eq!(judged(&scheduler), 1, "{id}");
        }
    })
    .await;
}

#[tokio::test]
async fn an_instance_takes_a_judges_task_with_room_only_once_its_secret_is_the_accepted_one() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_judge_place();
        watched_secret(scratch.store(), "1").await;
        let secret = watched_secret(scratch.store(), "2").await;
        plant_lapsed_judge(scratch, "judged", "profiles", Duration::from_secs(1)).await;
        let (store, _gate) = shared_store(scratch);
        let without = settled(Arc::clone(&store), &live, &folders, NODE);
        assert!(without.claim_pass().await.unwrap().is_empty());
        let scheduler = judging(settled(store, &live, &folders, NODE), secret.clone());
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(scratch.attempts("judged").await, 0, "{}", scratch.name());

        store_accepts(scratch, &secret.0, &secret.1).await;
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["judged"]);
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_judge_whose_secret_is_replaced_while_it_stands_in_line_gives_its_slot_up_and_waits() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = TinyLive::new(JUDGED).into_shared();
    let (key, watch) = watched_secret(scratch.store(), "1").await;
    let scheduler =
        scheduler(scratch.store(), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
    let scheduler = judging(scheduler, (key.clone(), Arc::clone(&watch)));
    let policy = screened_by(&live, &["bert"]);
    plant_pinned_judge(scratch.store().as_ref(), "judged", &policy, None).await;
    let busy = scheduler.run_slots().acquire(Bulk).await;
    let run = waiting_for_slot(&scheduler, "judged").await;

    let store = scratch.store();
    store
        .replace_secret_id(secret("2").id(), NODE)
        .await
        .unwrap();
    assert!(!watch.refresh().await.unwrap());
    drop(busy);
    let slots = || scheduler.run_slots().snapshot().both();
    // Long enough for a run that kept its slot to have finished.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(slots(), (1, 0, 0));
    assert!(!run.started());

    store_accepts(&scratch, &key, &watch).await;
    let task = finished(store.as_ref(), "judged").await;
    assert_eq!(task.state, TaskState::Completed, "{:?}", task.error);
}

#[tokio::test]
async fn a_judge_task_that_still_needs_a_model_no_instance_has_waits_out_the_grace_and_fails() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let live = TinyLive::new(JUDGED).with_webhooks();
        let (live, folders) = live.into_shared();
        let (store, _gate) = shared_store(scratch);
        let secret = watched_secret(scratch.store(), "1").await;
        let mut policy = screened_by(&live, &["gone"]);
        policy.on_missing = OnMissing::Partial;
        for id in ["needs", "screened"] {
            plant_pinned_judge(store.as_ref(), id, &policy, Some(&crashed())).await;
        }
        // The failed screen of `gone` stands, so that task needs no model.
        let mut screen = StepResult::queued(
            Unit::Field(0),
            "gone".parse().unwrap(),
            "gone".parse().unwrap(),
            ValueRef::Input,
        );
        screen.state = StepState::Failed;
        screen.error = Some(TaskError::inference("broken"));
        let results = [(screen.slot(), Update::new(&screen, None))];
        let written = store.write_batch("screened", Fence::Claim(CRASHED), &results);
        assert!(written.await.unwrap());
        for id in ["needs", "screened"] {
            scratch.expire_lease(id, Duration::from_secs(1)).await;
        }
        let scheduler = judging(settled(store, &live, &folders, NODE), secret.clone());

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["screened"]);
        let store = scratch.store();
        let task = finished(store.as_ref(), "screened").await;
        assert_eq!(task.state, TaskState::Completed, "{:?}", task.error);
        let task = store.get_task("needs").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", scratch.name());
        assert_eq!(scratch.attempts("needs").await, 0);

        scratch.expire_lease("needs", PAST_THE_GRACE).await;
        // Another instance: this one leaves the task alone for a while.
        let (store, _gate) = shared_store(scratch);
        let later = judging(settled(store, &live, &folders, NODE), secret);
        assert!(later.claim_pass().await.unwrap().is_empty());
        let task = scratch.store().get_task("needs").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        let error = task.error.unwrap();
        assert_eq!(error.kind, ErrorKind::ModelUnavailable);
        assert!(error.message.contains("model `gone`"), "{}", error.message);
        idle(&scheduler).await;
        assert_eq!((judged(&scheduler), judged(&later)), (0, 0));
    })
    .await;
}

#[tokio::test]
async fn an_instance_with_other_judges_fails_a_task_of_a_removed_one_only_after_the_whole_grace() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let live = TinyLive::new(JUDGED).with_webhooks();
        let (live, folders) = live.into_shared();
        let (store, _gate) = shared_store(scratch);
        let secret = watched_secret(scratch.store(), "1").await;
        let scheduler = judging(settled(store, &live, &folders, NODE), secret);
        // Past half the grace, not past the grace.
        plant_lapsed_judge(scratch, "judged", "gone", LONG * 9).await;
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        let store = scratch.store();
        let task = store.get_task("judged").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", scratch.name());

        scratch.expire_lease("judged", PAST_THE_GRACE).await;
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        failed_without_its_judge(store.as_ref(), "judged").await;
        assert!(scheduler.admission().taken().judges.is_empty());
    })
    .await;
}

#[tokio::test]
async fn cancelled_and_overdue_tasks_of_a_full_judge_are_ended() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_judge_place();
        let (store, _gate) = shared_store(scratch);
        for id in ["a-cancelled", "b-overdue", "c-waiting"] {
            plant_lapsed_judge(scratch, id, "profiles", Duration::from_secs(1)).await;
        }
        assert!(store.request_cancel("a-cancelled").await.unwrap());
        scratch
            .pass_deadline("b-overdue", Duration::from_secs(1))
            .await;
        let secret = watched_secret(scratch.store(), "1").await;
        let scheduler = judging(settled(store, &live, &folders, NODE), secret);
        fill_judge(scheduler.admission(), &live);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["a-cancelled"]);
        idle(&scheduler).await;
        let state = async |id: &str| {
            let task = scratch.store().get_task(id).await.unwrap();
            task.unwrap().state
        };
        assert_eq!(state("a-cancelled").await, TaskState::Cancelled);
        assert_eq!(state("b-overdue").await, TaskState::Failed);
        assert_eq!(state("c-waiting").await, TaskState::Queued);
        assert_eq!(misses(&live), 1, "{}", scratch.name());
        assert_eq!(judged(&scheduler), 1);
    })
    .await;
}

#[tokio::test]
async fn a_refusal_of_a_judges_task_for_memory_ends_the_pass() {
    let scratch = Scratch::sqlite().await;
    let mut tiny = TinyLive::new(JUDGED);
    tiny.live.max_memory_bytes = Some(1);
    let (live, folders) = tiny.into_shared();
    let (store, _gate) = shared_store(&scratch);
    plant_lapsed_judge(&scratch, "a-refused", "profiles", Duration::from_secs(1)).await;
    // Finishing it takes no room, so only the end of the pass leaves it.
    plant_lapsed(&scratch, &live, &folders, "b-cancelled", Interactive).await;
    assert!(store.request_cancel("b-cancelled").await.unwrap());
    let secret = watched_secret(scratch.store(), "1").await;
    let scheduler = judging(settled(store, &live, &folders, NODE), secret);

    assert!(scheduler.claim_pass().await.unwrap().is_empty());
    assert_eq!(scratch.attempts("b-cancelled").await, 0);
    assert_eq!(judged(&scheduler), 0);
}

#[tokio::test]
async fn a_restart_takes_over_every_task_of_a_judge_whatever_its_limit_and_secret() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = one_judge_place();
    let (store, gate) = stalled(scratch.store(), false);
    // Their leases have not even lapsed.
    for id in ["a-first", "b-second"] {
        plant_judge(
            store.as_ref(),
            id,
            Some("profiles"),
            "policy-1",
            Some(&crashed()),
        )
        .await;
    }
    watched_secret(scratch.store(), "1").await;
    let (key, watch) = watched_secret(scratch.store(), "2").await;
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    let scheduler = judging(scheduler, (key.clone(), Arc::clone(&watch)));
    gate.hold_call("set_task_state");
    assert_eq!(
        scheduler.claim_pass().await.unwrap(),
        ["a-first", "b-second"]
    );
    assert_eq!(judged(&scheduler), 2);
    gate.release_call();
    store_accepts(&scratch, &key, &watch).await;
    idle(&scheduler).await;
    assert_eq!(judged(&scheduler), 0);
}
