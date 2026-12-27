//! Deadlines: the run of a task this node holds fails with the deadline's
//! error, whatever it is doing, and a claim pass fails an overdue task nobody
//! holds, whatever this node lacks to run it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::plan::StepName;
use apollo_domain::subject::{Subject, SubjectField};
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, TaskState, WorkClass};
use apollo_domain::{ErrorKind, TaskError};
use apollo_storage::Lease;
use apollo_storage::dto::{OwnerScope, PendingEvent};
use apollo_storage::store::Storage;

use super::fixture::{
    LONG, NODE, OTHER_NODE, PAST_THE_GRACE, crash_too_often, crashed, fill, finished, idle, judged,
    judging, misses, one_place_each, plant, plant_due, plant_lapsed, plant_pinned_judge,
    result_states, scheduler, screened_by, settled, shared_store, stalled, submit_to, take_over,
    tiny, tiny_with_webhooks, until, waiting_for_slot, watched_secret,
};
use crate::live::Live;
use crate::runner::RunEnd;
use crate::scheduler::{RunLease, Scheduler, StopCause};
use crate::submit::{Claim, JudgeSubmission};
use crate::testing::HeldLoad;
use crate::testing::config::{CLASSIFY, JUDGED, ORDERED, WITHOUT_VIT};
use crate::testing::fail_finish::FailFinish;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::plant_judge;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

/// A deadline that passes in the test. Only for a run that needs no model:
/// long enough to plant the task and claim it, also on a slow machine.
const DUE: Duration = Duration::from_secs(15);

/// A deadline that never passes in the test, which stops the run itself, as
/// the timer would.
const FAR: Duration = Duration::from_secs(60 * 60);

/// `toml` over the tiny models with webhooks on, `held`'s model waiting at
/// its load.
fn held_live(toml: &str, held: &HeldLoad) -> (Arc<Live>, TinyFolders) {
    let hook: LoadHook = Arc::new(held.hook());
    TinyLive::with_load_hook(toml, &hook)
        .with_webhooks()
        .into_shared()
}

/// The task `id` of `scratch`, its deadline a second ago, as stored.
async fn overdue(scratch: &Scratch, id: &str) -> Task {
    scratch.pass_deadline(id, Duration::from_secs(1)).await;
    scratch.store().get_task(id).await.unwrap().unwrap()
}

/// `due` failed with the deadline's error, which its row gave while it was
/// unfinished, and has no result.
async fn assert_failed_unrun(store: &dyn Storage, due: &Task) {
    let task = finished(store, &due.id).await;
    assert_eq!(task.state, TaskState::Failed, "{}", due.id);
    assert_eq!(task.error, Some(due.deadline_error()), "{}", due.id);
    assert!(result_states(store, &due.id).await.is_empty());
}

/// `due` failed with the deadline's error, which its row gave while it was
/// unfinished, with one FINISHED event, and `scheduler` gave its places back
/// and keeps no claim.
async fn assert_expired(store: &dyn Storage, scheduler: &Scheduler, due: &Task) {
    assert_expired_with(store, scheduler, due, due.deadline_error()).await;
}

/// [`assert_expired`], with `error`.
async fn assert_expired_with(
    store: &dyn Storage, scheduler: &Scheduler, due: &Task, error: TaskError,
) {
    let task = finished(store, &due.id).await;
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error, Some(error));
    assert_eq!(
        store.pending_events().await.unwrap(),
        [PendingEvent {
            task_id: due.id.clone(),
            state: TaskState::Failed,
        }]
    );
    idle(scheduler).await;
    assert_eq!(scheduler.admission().in_flight(), 0);
    assert!(scheduler.to_hand_back().is_empty());
}

fn unregistered_run() -> RunLease {
    RunLease::new("1", "t".into(), Instant::now(), false)
}

#[test]
fn a_run_stopped_by_its_deadline_ends_expired_whatever_it_came_to_unless_its_claim_is_lost() {
    let task = Task::new("1", TaskKind::Classify, "plan", RunProfile::Normal, None);
    let expired = RunEnd::Expired(task.deadline_error());
    let ends = [
        RunEnd::Done { stopped_by: None },
        RunEnd::Done {
            stopped_by: Some("vit".parse::<StepName>().unwrap()),
        },
        RunEnd::Failed(TaskError::inference("broken")),
        RunEnd::Cancelled,
    ];
    for end in ends {
        let run = unregistered_run();
        assert_eq!(run.end(&task, end.clone()), end);
        run.stop(StopCause::Expired);
        assert_eq!(run.end(&task, end.clone()), expired, "{end:?}");
        assert_eq!(run.end(&task, RunEnd::Lost), RunEnd::Lost);
        run.lose();
        assert_eq!(run.end(&task, end), RunEnd::Lost);

        let cancelled = unregistered_run();
        cancelled.stop(StopCause::Cancelled);
        cancelled.stop(StopCause::Expired);
        assert_eq!(
            cancelled.end(&task, RunEnd::Cancelled),
            RunEnd::Cancelled,
            "the first cause stays"
        );
    }
}

#[tokio::test]
async fn a_task_whose_deadline_passes_while_it_waits_for_a_slot_fails_before_it_has_one() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let scheduler = scheduler(store, &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
        let _busy = scheduler.run_slots().acquire(WorkClass::Interactive).await;
        // A run that moves its task to processing never finishes it.
        gate.hold_call("set_task_state");
        let due = plant_due(inner.as_ref(), &live, &folders, "queued", "classify", DUE).await;
        waiting_for_slot(&scheduler, "queued").await;
        // Nor does one that reads its plan, once the claim has.
        gate.hold_also("revision");

        assert_expired(inner.as_ref(), &scheduler, &due).await;
        assert_eq!(scheduler.run_slots().snapshot().both(), (1, 1, 0));
        assert!(
            result_states(inner.as_ref(), "queued").await.is_empty(),
            "{}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn a_judge_submitted_here_that_waits_for_a_slot_past_its_deadline_fails_without_a_takeover() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(JUDGED).with_webhooks().into_shared();
        let store = scratch.store();
        let (secret, watch) = watched_secret(Arc::clone(&store), "1").await;
        let scheduler =
            scheduler(Arc::clone(&store), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
        let scheduler = judging(scheduler, (secret.clone(), Arc::clone(&watch)));
        let _busy = scheduler.run_slots().acquire(WorkClass::Interactive).await;
        let submit = submit_to(&store, &live, &scheduler).with_judges(
            Some(secret),
            Some(watch),
            Arc::default(),
        );
        let submission = JudgeSubmission {
            judge: "profiles".parse().unwrap(),
            subject_key: "user-1".to_string().try_into().unwrap(),
            subject: Subject {
                fields: vec![SubjectField {
                    name: "bio".parse().unwrap(),
                    text: "a bio".into(),
                }],
                ..Subject::default()
            },
            metadata: BTreeMap::new(),
            passthrough: BTreeMap::new(),
            request_id: None,
            deadline_seconds: Some(1),
        };
        let scope = OwnerScope::All;
        let submitted = submit.judge(&live, submission, None, &scope).await;
        let id = submitted.unwrap().id;

        // No claim pass runs here: only the submission's own timer can end it.
        let due = finished(store.as_ref(), &id).await;
        assert!(due.deadline_at.is_some(), "{}", scratch.name());
        assert_expired(store.as_ref(), &scheduler, &due).await;
        assert_eq!(due.error.unwrap().kind, ErrorKind::Timeout);
        assert_eq!(scratch.attempts(&id).await, 0);
        assert_eq!(judged(&scheduler), 0);
    })
    .await;
}

/// What a judge's run waits for when it is stopped.
#[derive(Debug, Clone, Copy, PartialEq)]
enum JudgeWait {
    Secret,
    Slot,
    /// The model of its second stage.
    Load,
    /// A read of the database.
    Read,
}

#[tokio::test]
async fn a_judge_stopped_whatever_it_waits_for_ends_at_once() {
    let second = "[models.second]\narchitecture = \"bert\"\npath = \"{models}/bert\"\n\
                  id2label = { 0 = \"ok\", 1 = \"toxic\" }\n";
    let waits = [
        JudgeWait::Secret,
        JudgeWait::Slot,
        JudgeWait::Load,
        JudgeWait::Read,
    ];
    let held = HeldLoad::new("second");
    let (live, folders) = held_live(&format!("{second}{JUDGED}"), &held);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        watched_secret(Arc::clone(&store), "1").await;
        for wait in waits {
            for cause in [StopCause::Expired, StopCause::Cancelled] {
                let case = format!("{}, {wait:?}, {cause:?}", scratch.name());
                let fill = if wait == JudgeWait::Secret { "2" } else { "1" };
                let secret = watched_secret(Arc::clone(&store), fill).await;
                let (held_store, gate) = stalled(scratch.store(), false);
                let scheduler =
                    scheduler(held_store, &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
                let scheduler = judging(scheduler, secret);
                let mut busy = None;
                if wait == JudgeWait::Slot {
                    busy = Some(scheduler.run_slots().acquire(WorkClass::Bulk).await);
                }
                let id = format!("{wait:?}-{cause:?}");
                let policy = screened_by(&live, &["bert", "second"]);
                let ours = Lease::new("submitted", NODE, "process-1", LONG);
                plant_pinned_judge(store.as_ref(), &id, &policy, Some(&ours)).await;
                let due = store.get_task(&id).await.unwrap().unwrap();
                if wait == JudgeWait::Read {
                    gate.hold_call("results");
                }
                let missed = misses(&live);
                let registered = scheduler.register(&id, ours.token.into(), Instant::now(), false);
                let run = Arc::clone(&registered.lease);
                let ended = scheduler.spawn_run(registered);

                let slots = || scheduler.run_slots().snapshot().both();
                let waiting = match wait {
                    JudgeWait::Secret => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        // A run that waits for its secret takes no place, and a
                        // drain hands it back.
                        slots() == (1, 0, 0) && !run.started()
                    }
                    JudgeWait::Slot => {
                        until(Duration::from_secs(30), || slots() == (1, 1, 1)).await
                            && !run.started()
                    }
                    JudgeWait::Read => {
                        until(Duration::from_secs(30), || run.started()).await
                            && !ended.is_finished()
                    }
                    JudgeWait::Load => {
                        while result_states(store.as_ref(), &id).await.is_empty() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        until(Duration::from_secs(30), || held.held() == 1).await
                    }
                };
                assert!(waiting, "{case}: {:?}", slots());
                if cause == StopCause::Cancelled {
                    assert!(store.request_cancel(&id).await.unwrap());
                }
                assert!(run.stop(cause));

                // What it waits for never comes.
                let limit = Duration::from_secs(30);
                tokio::time::timeout(limit, ended)
                    .await
                    .expect(&case)
                    .unwrap();
                let task = store.get_task(&id).await.unwrap().unwrap();
                match cause {
                    StopCause::Expired => {
                        assert_eq!(task.state, TaskState::Failed, "{case}");
                        assert_eq!(task.error, Some(due.deadline_error()), "{case}");
                        assert_eq!(misses(&live), missed + 1, "{case}");
                    }
                    _ => {
                        assert_eq!(task.state, TaskState::Cancelled, "{case}");
                        assert_eq!(misses(&live), missed, "{case}");
                    }
                }
                assert!(store.judgement(&id).await.unwrap().is_none(), "{case}");
                gate.release_call();
                let screens = result_states(store.as_ref(), &id).await;
                let finished = match wait {
                    JudgeWait::Load => BTreeMap::from([("bert".to_string(), StepState::Done)]),
                    _ => BTreeMap::new(),
                };
                assert_eq!(screens, finished, "{case}");
                drop(busy);
                assert_eq!(slots(), (1, 0, 0), "{case}");
            }
        }
    })
    .await;
    held.release();
}

#[tokio::test]
async fn only_a_claim_with_a_deadline_arms_a_timer() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let scheduler = scheduler(scratch.store(), &live, &folders, NODE, LONG);
    for deadline_in in [None, Some(FAR)] {
        let claim = Claim {
            token: "t".into(),
            claimed_at: Instant::now(),
            pinned_here: false,
            deadline_in,
        };
        let registered = scheduler.register_unless_closing("1", claim).unwrap();
        assert_eq!(registered.deadline_timer.is_some(), deadline_in.is_some());
    }
}

#[tokio::test]
async fn a_task_whose_deadline_passes_while_a_model_loads_fails_and_keeps_its_finished_step() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let held = HeldLoad::new("alpha");
        let (live, folders) = held_live(ORDERED, &held);
        let store = scratch.store();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let due = plant_due(store.as_ref(), &live, &folders, "loading", "ordered", FAR).await;
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["loading"]);
        assert!(
            until(Duration::from_secs(30), || held.held() == 1).await,
            "the run never waited for the load"
        );
        let run = scheduler.run_of("loading").expect("the run");
        assert!(run.stop(StopCause::Expired));

        // The load is still held.
        assert_expired(store.as_ref(), &scheduler, &due).await;
        let states = result_states(store.as_ref(), "loading").await;
        assert_eq!(
            states.get("zeta"),
            Some(&StepState::Done),
            "{}",
            scratch.name()
        );
        assert_ne!(states.get("alpha"), Some(&StepState::Done));
        held.release();
    })
    .await;
}

#[tokio::test]
async fn a_task_claimed_after_its_deadline_fails_and_runs_no_model() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let held = HeldLoad::new("vit");
        let (live, folders) = held_live(CLASSIFY, &held);
        let store = scratch.store();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let passed = Duration::from_millis(1);
        let due = plant_due(store.as_ref(), &live, &folders, "late", "classify", passed).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        scheduler.claim_pass().await.unwrap();

        assert_expired(store.as_ref(), &scheduler, &due).await;
        assert_eq!(held.held(), 0, "{}", scratch.name());
        assert!(result_states(store.as_ref(), "late").await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_deadline_does_nothing_once_its_run_ended_also_to_a_later_run_of_the_task() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    // Held so the test sees the run before it ends.
    gate.hold_call("set_task_state");
    plant_due(inner.as_ref(), &live, &folders, "quick", "classify", FAR).await;
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["quick"]);
    let first = scheduler.run_of("quick").expect("the run");
    gate.release_call();
    let task = finished(inner.as_ref(), "quick").await;
    assert_eq!(task.state, TaskState::Completed);
    idle(&scheduler).await;

    assert_eq!(first.stop_cause(), None);

    // No await until the registration is gone: its timer can't fire before.
    let left = Duration::from_millis(100);
    let mut ended = scheduler.register("quick", "ended".into(), Instant::now(), false);
    ended.arm_deadline(left);
    let earlier = Arc::clone(&ended.lease);
    drop(ended);
    let later = scheduler.register("quick", "later".into(), Instant::now(), false);
    tokio::time::sleep(left * 5).await;
    assert_eq!(earlier.stop_cause(), None);
    assert_eq!(later.lease.stop_cause(), None);
}

#[tokio::test]
async fn a_task_without_a_deadline_waits_for_its_slot_until_it_gets_it() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let scheduler =
        scheduler(Arc::clone(&store), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
    let busy = scheduler.run_slots().acquire(WorkClass::Interactive).await;
    plant(store.as_ref(), &live, &folders, "patient", None, None).await;
    let run = waiting_for_slot(&scheduler, "patient").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(run.stop_cause(), None);
    drop(busy);
    let task = finished(store.as_ref(), "patient").await;
    assert_eq!(task.state, TaskState::Completed);
}

#[tokio::test]
async fn a_run_whose_claim_is_lost_before_the_deadline_writes_nothing() {
    // The run learns of the loss before its deadline, or not at all.
    for told in [true, false] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let (live, folders) = tiny_with_webhooks();
            let store = scratch.store();
            let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
                .with_max_concurrent(1, 1);
            let _busy = scheduler.run_slots().acquire(WorkClass::Interactive).await;
            let id = if told { "told" } else { "untold" };
            plant_due(store.as_ref(), &live, &folders, id, "classify", FAR).await;
            let run = waiting_for_slot(&scheduler, id).await;
            take_over(store.as_ref(), id).await;
            if told {
                scheduler.renew().await;
            }
            assert_eq!(run.stop(StopCause::Expired), !told);
            idle(&scheduler).await;

            let cause = if told {
                StopCause::Lost
            } else {
                StopCause::Expired
            };
            assert_eq!(run.stop_cause(), Some(cause), "{id} on {}", scratch.name());
            let task = store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Queued, "{id} on {}", scratch.name());
            assert_eq!(task.error, None);
            assert!(result_states(store.as_ref(), id).await.is_empty());
            assert!(store.pending_events().await.unwrap().is_empty());
            assert_eq!(
                scratch.lease(id).await.0.as_deref(),
                Some("node-b/process-1")
            );
            assert_eq!(scheduler.admission().in_flight(), 0);
        })
        .await;
    }
}

#[tokio::test]
async fn a_run_whose_results_fail_to_store_at_its_deadline_ends_with_the_deadlines_error() {
    let scratch = Scratch::sqlite().await;
    let held = HeldLoad::new("vit");
    let (live, folders) = held_live(CLASSIFY, &held);
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    // The step is marked running; nothing after that is stored.
    gate.fail_call("write_batch", 1, usize::MAX);
    let due = plant_due(inner.as_ref(), &live, &folders, "broken", "classify", FAR).await;
    assert_eq!(scheduler.claim_pass().await.unwrap(), ["broken"]);
    assert!(
        until(Duration::from_secs(30), || held.held() == 1).await,
        "the run never waited for the load"
    );
    let run = scheduler.run_of("broken").expect("the run");
    assert!(run.stop(StopCause::Expired));

    // It was running.
    let error = due.cut_off_error();
    assert_expired_with(inner.as_ref(), &scheduler, &due, error).await;
    held.release();
}

#[tokio::test]
async fn a_run_whose_finish_failed_on_every_try_ends_with_the_deadlines_error() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny_with_webhooks();
    let inner = scratch.store();
    // As many as one run tries; the finish after them lands.
    let store = FailFinish::new(Arc::clone(&inner), 3);
    let failures = Arc::clone(&store.failures);
    let scheduler =
        scheduler(Arc::new(store), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
    let _busy = scheduler.run_slots().acquire(WorkClass::Interactive).await;
    let due = plant_due(inner.as_ref(), &live, &folders, "unlucky", "classify", FAR).await;
    let run = waiting_for_slot(&scheduler, "unlucky").await;
    assert!(run.stop(StopCause::Expired));

    assert_expired(inner.as_ref(), &scheduler, &due).await;
    assert_eq!(failures.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_overdue_task_nobody_holds_is_failed_by_the_next_pass_without_reading_its_plan() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let (store, gate) = shared_store(scratch);
        plant_lapsed(scratch, &live, &folders, "late", WorkClass::Interactive).await;
        let due = overdue(scratch, "late").await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        // A pass that read the plan would wait here for good.
        gate.hold_call("revision");

        let pass = tokio::time::timeout(Duration::from_secs(30), scheduler.claim_pass()).await;
        let taken = pass.expect("the pass read the plan").unwrap();
        assert!(taken.is_empty(), "failed, not run");
        assert_failed_unrun(store.as_ref(), &due).await;
        assert_expired(store.as_ref(), &scheduler, &due).await;

        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn an_overdue_task_is_failed_by_a_node_that_had_found_it_cannot_run_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (theirs, _their_folders) = tiny("");
        let (ours, folders) = TinyLive::new(WITHOUT_VIT).into_shared();
        let (store, _gate) = shared_store(scratch);
        for id in ["found", "found-cancelled"] {
            plant_lapsed(scratch, &theirs, &folders, id, WorkClass::Interactive).await;
        }
        let scheduler = settled(Arc::clone(&store), &ours, &folders, NODE);
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        let mut unrunnable = scheduler.unrunnable_tasks();
        unrunnable.sort();
        assert_eq!(unrunnable, ["found", "found-cancelled"]);

        let due = overdue(scratch, "found").await;
        assert!(store.request_cancel("found-cancelled").await.unwrap());
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["found-cancelled"]);
        assert_failed_unrun(store.as_ref(), &due).await;
        let cancelled = finished(store.as_ref(), "found-cancelled").await;
        assert_eq!(cancelled.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn an_overdue_task_whose_cancel_was_requested_finishes_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let (store, _gate) = shared_store(scratch);
        plant_lapsed(scratch, &live, &folders, "both", WorkClass::Interactive).await;
        overdue(scratch, "both").await;
        assert!(store.request_cancel("both").await.unwrap());
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

        assert_eq!(scheduler.claim_pass().await.unwrap(), ["both"]);
        let task = finished(store.as_ref(), "both").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert_eq!(task.error, None);
        idle(&scheduler).await;
        assert_eq!(store.count_pending_events().await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn an_overdue_task_whose_judge_no_instance_has_fails_for_its_deadline_before_and_after_the_grace()
 {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        for (id, unheld) in [
            ("within", Duration::from_secs(1)),
            ("after", PAST_THE_GRACE),
        ] {
            plant_judge(
                store.as_ref(),
                id,
                Some("gone"),
                "policy-1",
                Some(&crashed()),
            )
            .await;
            scratch.expire_lease(id, unheld).await;
            let due = overdue(scratch, id).await;

            assert!(scheduler.claim_pass().await.unwrap().is_empty());
            assert_failed_unrun(store.as_ref(), &due).await;
            assert_eq!(
                due.deadline_error().message,
                "the deadline of 1 s for judge `gone` passed"
            );
        }
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn an_overdue_task_a_takeover_would_fail_anyway_fails_for_its_deadline() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        let lease = crashed();
        let pin = Some(OTHER_NODE);
        plant(store.as_ref(), &live, &folders, "orphan", Some(&lease), pin).await;
        scratch.expire_lease("orphan", PAST_THE_GRACE).await;
        plant(
            store.as_ref(),
            &live,
            &folders,
            "poison",
            Some(&lease),
            None,
        )
        .await;
        crash_too_often(store.as_ref(), "poison").await;
        scratch.expire_lease("poison", Duration::from_secs(1)).await;
        let orphan = overdue(scratch, "orphan").await;
        let poison = overdue(scratch, "poison").await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);

        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_failed_unrun(store.as_ref(), &orphan).await;
        assert_failed_unrun(store.as_ref(), &poison).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_pass_without_room_for_either_class_still_fails_the_overdue_tasks() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = one_place_each(CLASSIFY);
        let (store, _gate) = shared_store(scratch);
        // The first two are refused, so the pass knows both classes are full.
        for (id, class) in [
            ("a-interactive", WorkClass::Interactive),
            ("a-bulk", WorkClass::Bulk),
            ("b-interactive", WorkClass::Interactive),
            ("b-bulk", WorkClass::Bulk),
        ] {
            plant_lapsed(scratch, &live, &folders, id, class).await;
        }
        let interactive = overdue(scratch, "b-interactive").await;
        let bulk = overdue(scratch, "b-bulk").await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        let full = [WorkClass::Interactive, WorkClass::Bulk];
        fill(scheduler.admission(), &live, &full);
        let before = scheduler.admission().in_flight();

        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_failed_unrun(store.as_ref(), &interactive).await;
        assert_failed_unrun(store.as_ref(), &bulk).await;
        for id in ["a-interactive", "a-bulk"] {
            assert_eq!(scratch.attempts(id).await, 0, "{id} on {}", scratch.name());
        }
        assert_eq!(scheduler.admission().in_flight(), before);
    })
    .await;
}

#[tokio::test]
async fn a_restart_fails_the_overdue_tasks_whoever_held_them_and_runs_no_model() {
    let scratch = Scratch::sqlite().await;
    let held = HeldLoad::new("vit");
    let (live, folders) = held_live(CLASSIFY, &held);
    let store = scratch.store();
    // Their leases have not even lapsed.
    let lease = crashed();
    let pin = Some(OTHER_NODE);
    plant(store.as_ref(), &live, &folders, "pinned", Some(&lease), pin).await;
    plant_judge(
        store.as_ref(),
        "judged",
        Some("gone"),
        "policy-1",
        Some(&lease),
    )
    .await;
    let pinned = overdue(&scratch, "pinned").await;
    let judged = overdue(&scratch, "judged").await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

    assert_eq!(scheduler.recover().await.unwrap(), 0);
    assert_failed_unrun(store.as_ref(), &pinned).await;
    assert_failed_unrun(store.as_ref(), &judged).await;
    assert_eq!(store.count_pending_events().await.unwrap(), 2);
    assert_eq!(held.held(), 0);
    assert_eq!(scheduler.admission().in_flight(), 0);
}

#[tokio::test]
async fn a_deadline_that_passes_between_the_read_and_the_claim_comes_before_the_missing_judge() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, gate) = shared_store(scratch);
        plant_judge(
            store.as_ref(),
            "judged",
            Some("gone"),
            "policy-1",
            Some(&crashed()),
        )
        .await;
        scratch.expire_lease("judged", PAST_THE_GRACE).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        gate.hold_call("claim_task");
        let before = gate.calls();
        let passing = scheduler.clone();
        let pass = tokio::spawn(async move { passing.claim_pass().await.unwrap() });
        // The page, the task, and the claim, which waits.
        assert!(until(Duration::from_secs(30), || gate.calls() - before == 3).await);

        // The error is of the row as the pass read it.
        let due = store.get_task("judged").await.unwrap().unwrap();
        overdue(scratch, "judged").await;
        gate.release_call();
        assert!(pass.await.unwrap().is_empty());
        assert_failed_unrun(store.as_ref(), &due).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_pass_leaves_this_nodes_own_overdue_run_to_its_timer() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let (store, gate) = shared_store(scratch);
        // The run waits at its first write, past its deadline.
        gate.hold_call("set_task_state");
        let due = plant_due(store.as_ref(), &live, &folders, "own", "classify", DUE).await;
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["own"]);
        let run = scheduler.run_of("own").expect("the run");
        assert!(
            until(Duration::from_secs(30), || run.stop_cause()
                == Some(StopCause::Expired))
            .await
        );

        // Not even with its lease lapsed.
        scratch.expire_lease("own", Duration::from_secs(1)).await;
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(scratch.attempts("own").await, 0, "{}", scratch.name());
        assert!(!run.lost());
        let task = store.get_task("own").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued);

        gate.release_call();
        assert_expired(store.as_ref(), &scheduler, &due).await;
        assert_eq!(scratch.attempts("own").await, 0);
    })
    .await;
}

#[tokio::test]
async fn a_deadline_counts_as_missed_only_where_its_failure_is_written_for_a_judge_here() {
    let (live, folders) = TinyLive::new(JUDGED).into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let secret = watched_secret(Arc::clone(&store), "1").await;
        let scheduler =
            scheduler(Arc::clone(&store), &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
        let scheduler = judging(scheduler, secret);
        let _busy = scheduler.run_slots().acquire(WorkClass::Bulk).await;
        let before = misses(&live);

        // Another instance finishes the task.
        let policy = screened_by(&live, &["bert"]);
        plant_pinned_judge(store.as_ref(), "lost", &policy, None).await;
        let run = waiting_for_slot(&scheduler, "lost").await;
        take_over(store.as_ref(), "lost").await;
        assert!(run.stop(StopCause::Expired));
        idle(&scheduler).await;
        let lost = store.get_task("lost").await.unwrap().unwrap();
        assert!(!lost.state.is_terminal(), "{}", scratch.name());
        assert_eq!(misses(&live), before, "{}", scratch.name());

        // On SQLite the passes below would take it from its holder.
        store.delete_task("lost").await.unwrap().unwrap();

        // A cancel this run hasn't learnt of was stored first.
        plant_pinned_judge(store.as_ref(), "cancelled", &policy, None).await;
        let run = waiting_for_slot(&scheduler, "cancelled").await;
        assert!(store.request_cancel("cancelled").await.unwrap());
        assert!(run.stop(StopCause::Expired));
        let cancelled = finished(store.as_ref(), "cancelled").await;
        assert_eq!(cancelled.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(misses(&live), before, "{}", scratch.name());

        // Neither a Classify nor a task of a judge that isn't here.
        plant_due(store.as_ref(), &live, &folders, "plain", "classify", FAR).await;
        assert!(
            waiting_for_slot(&scheduler, "plain")
                .await
                .stop(StopCause::Expired)
        );
        plant_judge(store.as_ref(), "elsewhere", Some("gone"), "policy-1", None).await;
        overdue(scratch, "elsewhere").await;
        scheduler.claim_pass().await.unwrap();
        for (id, kind) in [
            ("plain", ErrorKind::WaitExpired),
            ("elsewhere", ErrorKind::Timeout),
        ] {
            let task = finished(store.as_ref(), id).await;
            assert_eq!(task.error.unwrap().kind, kind, "{id}");
        }
        idle(&scheduler).await;
        assert_eq!(misses(&live), before, "{}", scratch.name());
    })
    .await;
}
