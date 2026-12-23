//! Claim passes, and the runs of claimed and submitted tasks.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, StepState, TaskState, WorkClass};
use apollo_domain::{ErrorKind, MediaKind};
use apollo_storage::Lease;
use apollo_storage::dto::PendingEvent;
use apollo_storage::store::Storage;

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, judging, places, plant, plant_bulk,
    plant_pinned_judge, plant_revision, ppm, result_states, scheduler, screened_by, shared_store,
    stalled, submit_to, tiny, tiny_with_webhooks, until, watched_secret,
};
use crate::admission::Admission;
use crate::lifecycle::Lifecycle;
use crate::live::Live;
use crate::metrics::Metrics;
use crate::scheduler::Scheduler;
use crate::submit::{ClassifySubmission, Content, Submit};
use crate::testing::config::{CLASSIFY, JUDGED};
use crate::testing::live::TinyLive;
use crate::testing::plant_judge;
use crate::testing::recorder::Recorder;
use crate::testing::store::Scratch;
use crate::uploads::Uploads;
use crate::webhook::OutboxDelivery;

/// A scheduler on `store` and a submission that hands it the tasks it
/// stores, sharing one admission.
fn submit_and_scheduler(store: &Arc<dyn Storage>, live: &Arc<Live>) -> (Submit, Scheduler) {
    let admission = Admission::default();
    let uploads = Uploads::from_config(&live.config);
    let scheduler = Scheduler::new(
        Arc::clone(store),
        Arc::clone(live),
        admission,
        uploads.dir().to_path_buf(),
        NODE,
        PROCESS,
        LONG,
    );
    (submit_to(store, live, &scheduler), scheduler)
}

async fn image_submission(submit: &Submit) -> ClassifySubmission {
    let staged = submit
        .uploads()
        .stage(MediaKind::Image, ppm(1))
        .await
        .unwrap();
    ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(staged),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

#[tokio::test]
async fn a_submitted_task_runs_under_the_claim_its_submission_took() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, _folders) = tiny("");
        let store = scratch.store();
        let (submit, scheduler) = submit_and_scheduler(&store, &live);
        let submission = image_submission(&submit).await;
        let classified = submit.classify(&live, submission, None).await.unwrap();
        assert!(classified.claim.is_some(), "a stored task's claim");

        let task = finished(store.as_ref(), &classified.id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(
            result_states(store.as_ref(), &classified.id).await,
            BTreeMap::from([("vit".to_string(), StepState::Done)])
        );
        idle(&scheduler).await;
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its place is given back"
        );
        assert_eq!(scratch.attempts(&classified.id).await, 0);
    })
    .await;
}

#[tokio::test]
async fn a_pass_leaves_a_submission_that_is_stored_and_not_registered_yet() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, _folders) = tiny("");
        let inner = scratch.store();
        let (_, scheduler) = submit_and_scheduler(&inner, &live);
        // The create lands, and its answer is late.
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let submit = submit_to(&store, &live, &scheduler);
        let submission = image_submission(&submit).await;
        gate.shut_after("create_task", true);
        let classifying = tokio::spawn({
            let live = Arc::clone(&live);
            async move { submit.classify(&live, submission, None).await }
        });
        assert!(until(Duration::from_secs(30), || gate.is_shut()).await);
        let states = inner.count_tasks_by_state().await.unwrap();
        assert!(states.contains(&(TaskState::Queued, 1)), "{states:?}");
        assert!(scheduler.runs().is_empty());

        assert!(scheduler.later_pass().await.unwrap().is_empty());
        assert!(scheduler.runs().is_empty(), "{}", scratch.name());

        gate.open();
        let classified = classifying.await.unwrap().unwrap();
        let task = finished(inner.as_ref(), &classified.id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(scratch.attempts(&classified.id).await, 0);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_submitted_task_runs_when_its_caller_stopped_waiting_while_it_was_stored() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, _folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let (submit, scheduler) = submit_and_scheduler(&store, &live);
        let submission = image_submission(&submit).await;
        gate.hold_call("create_task");
        let calls = gate.calls();
        let classifying = tokio::spawn({
            let live = Arc::clone(&live);
            async move { submit.classify(&live, submission, None).await }
        });
        // The caller goes away while the task is being created.
        assert!(until(Duration::from_secs(10), || gate.calls() > calls + 1).await);
        classifying.abort();
        assert!(classifying.await.unwrap_err().is_cancelled());
        gate.release_call();

        let deadline = Instant::now() + Duration::from_secs(30);
        let completed = loop {
            let states = inner.count_tasks_by_state().await.unwrap();
            if states.contains(&(TaskState::Completed, 1)) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(
            completed,
            "the task runs to its finish ({})",
            scratch.name()
        );
        idle(&scheduler).await;
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its place is given back"
        );
    })
    .await;
}

#[tokio::test]
async fn a_run_whose_store_failed_for_a_moment_is_tried_again_under_its_claim_and_finishes() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    plant(inner.as_ref(), &live, &folders, "flaky", None, None).await;
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    // The run's first write fails, as when the database is busy.
    gate.fail_call("write_batch", 0, 1);
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["flaky"]);

    let task = finished(inner.as_ref(), "flaky").await;
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(
        result_states(inner.as_ref(), "flaky").await,
        BTreeMap::from([("vit".to_string(), StepState::Done)])
    );
    idle(&scheduler).await;
    assert!(scheduler.to_hand_back().is_empty(), "the claim was kept");
    assert_eq!(scheduler.admission().in_flight(), 0);
    assert_eq!(scratch.attempts("flaky").await, 0);
}

#[tokio::test]
async fn a_run_whose_store_keeps_failing_fails_its_task_and_writes_its_finished_event() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny_with_webhooks();
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    plant(inner.as_ref(), &live, &folders, "broken", None, None).await;
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    gate.fail_call("write_batch", 0, usize::MAX);
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["broken"]);

    let task = finished(inner.as_ref(), "broken").await;
    assert_eq!(task.state, TaskState::Failed);
    let error = task.error.expect("the run's error");
    assert_eq!(error.kind, ErrorKind::Internal);
    assert!(
        error.message.contains("Connection reset"),
        "{}",
        error.message
    );
    assert_eq!(
        inner.pending_events().await.unwrap(),
        [PendingEvent {
            task_id: "broken".into(),
            state: TaskState::Failed,
        }]
    );
    idle(&scheduler).await;
    assert!(scheduler.to_hand_back().is_empty());
    assert_eq!(scheduler.admission().in_flight(), 0);
}

#[tokio::test]
async fn a_claimed_task_runs_its_stored_revision_under_its_claim() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "open", None, None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["open"]);
        let task = finished(store.as_ref(), "open").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(
            result_states(store.as_ref(), "open").await,
            BTreeMap::from([("vit".to_string(), StepState::Done)])
        );
        assert_eq!(
            scratch.lease("open").await.0.as_deref(),
            Some("node-a/process-1")
        );
        assert_eq!(scratch.attempts("open").await, 0, "never claimed before");
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
        // Nothing is left to claim.
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn this_node_delivers_the_finished_event_its_finish_claimed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "hooked", None, None).await;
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

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["hooked"]);
        let task = finished(store.as_ref(), "hooked").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert!(
            until(Duration::from_secs(10), || !sink
                .finished("hooked")
                .is_empty())
            .await,
            "the event was never sent"
        );
        assert_eq!(sink.finished("hooked"), [TaskState::Completed]);
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn without_an_outbox_here_the_finished_event_is_left_to_any_instance() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "pending", None, None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["pending"]);
        let task = finished(store.as_ref(), "pending").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        let pending = store.pending_events().await.unwrap();
        assert!(
            pending.iter().any(|event| event.task_id == "pending"),
            "{pending:?}"
        );
        assert_eq!(
            scratch.outbox_claim("pending").await.0,
            None,
            "claimed by nobody"
        );
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_revision_is_not_stored_is_failed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant_revision(store.as_ref(), &folders, "lost", "missing", None, None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["lost"]);
        let task = finished(store.as_ref(), "lost").await;
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        let error = task.error.expect("the task's error");
        assert_eq!(error.kind, ErrorKind::Internal);
        assert!(error.message.contains("`missing`"), "{}", error.message);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_claimed_task_whose_cancel_was_requested_finishes_cancelled_without_running() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        // Its plan can't even be read: a run would fail it.
        plant_revision(store.as_ref(), &folders, "unwanted", "missing", None, None).await;
        assert!(store.request_cancel("unwanted").await.unwrap());
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["unwanted"]);
        let task = finished(store.as_ref(), "unwanted").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert!(result_states(store.as_ref(), "unwanted").await.is_empty());
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn two_schedulers_on_one_database_never_both_run_a_task() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        let ids: BTreeSet<String> = (0..8).map(|n| format!("task-{n}")).collect();
        for id in &ids {
            plant(store.as_ref(), &live, &folders, id, None, None).await;
        }
        let a = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let b = scheduler(Arc::clone(&store), &live, &folders, OTHER_NODE, LONG);

        let (by_a, by_b) = tokio::join!(a.claim_pass(), b.claim_pass());
        let (by_a, by_b) = (by_a.unwrap(), by_b.unwrap());
        let a_set: BTreeSet<String> = by_a.iter().cloned().collect();
        let b_set: BTreeSet<String> = by_b.iter().cloned().collect();
        assert!(
            a_set.is_disjoint(&b_set),
            "both ran {:?}",
            a_set.intersection(&b_set)
        );
        assert_eq!(by_a.len() + by_b.len(), ids.len(), "{}", scratch.name());
        assert_eq!(&a_set | &b_set, ids);

        for id in &ids {
            let task = finished(store.as_ref(), id).await;
            assert_eq!(task.state, TaskState::Completed, "{id}");
            assert_eq!(scratch.attempts(id).await, 0, "{id}");
            let (holder, _) = scratch.lease(id).await;
            let expected = if a_set.contains(id) {
                "node-a/process-1"
            } else {
                "node-b/process-1"
            };
            assert_eq!(holder.as_deref(), Some(expected), "{id}");
        }
        idle(&a).await;
        idle(&b).await;
        assert!(a.claim_pass().await.unwrap().is_empty());
        assert!(b.claim_pass().await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_pinned_task_is_claimed_only_by_its_node() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "pinned",
            None,
            Some(OTHER_NODE),
        )
        .await;
        let a = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let b = scheduler(Arc::clone(&store), &live, &folders, OTHER_NODE, LONG);

        assert!(
            a.claim_pass().await.unwrap().is_empty(),
            "{}",
            scratch.name()
        );
        assert_eq!(b.claim_pass().await.unwrap(), ["pinned"]);
        let task = finished(store.as_ref(), "pinned").await;
        assert_eq!(task.state, TaskState::Completed);
        idle(&b).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_claimed_after_a_restart_takes_a_resumed_place_until_it_finishes() {
    // One process's SQLite file, at startup: every unfinished task is taken,
    // whatever the limits say.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    let crashed = Lease::new("crashed", NODE, "process-0", LONG);
    plant(
        inner.as_ref(),
        &live,
        &folders,
        "resumed",
        Some(&crashed),
        None,
    )
    .await;
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    let admission = scheduler.admission().clone();
    // The one place for new work is taken.
    let busy = admission
        .admit(&live, WorkClass::Interactive, &["vit".to_string()])
        .unwrap();
    admission.hold("busy", busy);
    assert!(
        admission
            .admit(&live, WorkClass::Interactive, &["vit".to_string()])
            .is_err()
    );

    gate.hold_call("write_batch");
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["resumed"]);
    assert_eq!(admission.in_flight(), 2);
    assert_eq!(admission.taken().models.get("vit"), Some(&2));
    assert_eq!(
        scratch.attempts("resumed").await,
        1,
        "its claim was never handed back"
    );

    gate.release_call();
    let task = finished(inner.as_ref(), "resumed").await;
    assert_eq!(task.state, TaskState::Completed);
    idle(&scheduler).await;
    assert_eq!(admission.in_flight(), 1, "its place is given back");
    assert!(admission.release("busy"));
}

#[tokio::test]
async fn a_claim_on_a_shared_database_waits_for_room_for_new_work() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1");
    let (store, _gate) = shared_store(&scratch);
    plant(store.as_ref(), &live, &folders, "waiting", None, None).await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let admission = scheduler.admission().clone();
    let busy = admission
        .admit(&live, WorkClass::Interactive, &["vit".to_string()])
        .unwrap();
    admission.hold("busy", busy);

    assert!(scheduler.claim_pass().await.unwrap().is_empty());
    assert_eq!(admission.in_flight(), 1, "a refused claim takes no place");
    assert_eq!(
        scratch.lease("waiting").await.0,
        None,
        "claimed without room"
    );

    assert!(admission.release("busy"));
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["waiting"]);
    let task = finished(store.as_ref(), "waiting").await;
    assert_eq!(task.state, TaskState::Completed);
    idle(&scheduler).await;
    assert_eq!(admission.in_flight(), 0);
}

#[tokio::test]
async fn a_bulk_task_without_room_is_left_and_the_pass_goes_on() {
    let scratch = Scratch::sqlite().await;
    let mut tiny = TinyLive::new(CLASSIFY);
    tiny.live.max_pending_bulk = 1;
    let (live, folders) = tiny.into_shared();
    let (store, _gate) = shared_store(&scratch);
    plant(store.as_ref(), &live, &folders, "a-first", None, None).await;
    plant_bulk(store.as_ref(), &live, &folders, "b-bulk", None).await;
    plant(store.as_ref(), &live, &folders, "c-last", None, None).await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let admission = scheduler.admission().clone();
    admission.hold(
        "busy",
        admission.admit(&live, WorkClass::Bulk, &[]).unwrap(),
    );

    assert_eq!(scheduler.claim_pass().await.unwrap(), ["a-first", "c-last"]);
    assert_eq!(
        scratch.lease("b-bulk").await.0,
        None,
        "claimed without room"
    );
    assert_eq!(admission.taken().bulk, 1, "a refused claim takes no place");

    assert!(admission.release("busy"));
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["b-bulk"]);
    let task = finished(store.as_ref(), "b-bulk").await;
    assert_eq!(task.state, TaskState::Completed);
    idle(&scheduler).await;
    assert_eq!(admission.taken().bulk, 0);
}

#[tokio::test]
async fn a_run_waits_for_its_slot_in_the_line_of_its_tasks_class() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let ours = Lease::new("submitted", NODE, PROCESS, LONG);
    plant_judge(
        store.as_ref(),
        "bulk",
        Some("gone"),
        "policy-1",
        Some(&ours),
    )
    .await;
    plant(
        store.as_ref(),
        &live,
        &folders,
        "interactive",
        Some(&ours),
        None,
    )
    .await;
    let scheduler =
        scheduler(Arc::clone(&store), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
    let slots = scheduler.run_slots();
    let held = slots.acquire(WorkClass::Interactive).await;

    // The bulk task asks first and still runs last.
    let register = |id: &str| scheduler.register(id, ours.token.into(), Instant::now(), false);
    let bulk = scheduler.spawn_run(register("bulk"));
    assert!(until(LONG, || slots.snapshot().both() == (1, 1, 1)).await);
    let interactive = scheduler.spawn_run(register("interactive"));
    assert!(until(LONG, || slots.snapshot().both() == (1, 1, 2)).await);
    drop(held);
    bulk.await.unwrap();
    let first = store.get_task("interactive").await.unwrap().unwrap();
    assert_eq!(first.state, TaskState::Completed);
    interactive.await.unwrap();
    assert_eq!(slots.snapshot().both(), (1, 0, 0));
}

#[tokio::test]
async fn a_judge_task_is_queued_until_it_is_evaluated_and_running_until_it_finished() {
    let (live, folders) = TinyLive::new(JUDGED).into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let secret = watched_secret(Arc::clone(&inner), "1").await;
        let scheduler = judging(scheduler(store, &live, &folders, NODE, LONG), secret);
        let policy = screened_by(&live, &["bert"]);
        plant_pinned_judge(inner.as_ref(), "judged", &policy, None).await;
        let counts = || {
            let places = places(&scheduler);
            (places.queued(), places.running)
        };

        // Screened, and about to read what it is judged over.
        gate.hold_call("task_refs");
        gate.hold_also("finish_task");
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["judged"]);
        while result_states(inner.as_ref(), "judged").await.get("bert") != Some(&StepState::Done) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(counts(), (1, 0), "{}", scratch.name());

        gate.release_only("task_refs");
        assert!(until(LONG, || counts() == (0, 1)).await, "{:?}", counts());

        gate.release_call();
        let task = finished(inner.as_ref(), "judged").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(counts(), (0, 0), "{}", scratch.name());
    })
    .await;
}
