//! End times: the run of a task this main holds fails with the cut-off error,
//! whatever it is doing, and work that waits ends in a clean-up, whatever this
//! main lacks to run it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::plan::StepName;
use apollo_domain::task::{StepState, Task, TaskState, WorkClass};
use apollo_domain::{ErrorKind, TaskError};

use apollo_storage::dto::{Freed, PendingEvent};
use apollo_storage::store::Storage;

use super::fixture::{
    LONG, NODE, OTHER_NODE, crashed, finished, hold, idle, judging, misses, plant, plant_due,
    plant_pinned_judge, result_states, scheduler, screened_by, settled, stalled, take_over, tiny,
    tiny_with_webhooks, until, watched_secret,
};
use crate::live::Live;
use crate::runner::RunEnd;
use crate::scheduler::{HeldLease, Scheduler, Start, StopCause};
use crate::submit::Claim;
use crate::testing::HeldLoad;
use crate::testing::config::{CLASSIFY, JUDGED, ORDERED, WITHOUT_VIT};
use crate::testing::fail_finish::FailFinish;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::plant_judge;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

/// An end time that never passes in the test, which stops the run itself, as
/// the timer would.
const FAR: Duration = Duration::from_secs(60 * 60);

const HALF_A_MINUTE: Duration = Duration::from_secs(30);

/// `toml` over the tiny models with webhooks on, `held`'s model waiting at
/// its load.
fn held_live(toml: &str, held: &HeldLoad) -> (Arc<Live>, TinyFolders) {
    let hook: LoadHook = Arc::new(held.hook());
    TinyLive::with_load_hook(toml, &hook)
        .with_webhooks()
        .into_shared()
}

/// The run of `id`, taken by `scheduler` and waiting at the load of `held`.
async fn loading(scheduler: &Scheduler, held: &HeldLoad, id: &str) -> Arc<HeldLease> {
    assert_eq!(scheduler.pass().await, [id]);
    assert!(
        until(HALF_A_MINUTE, || held.held() == 1).await,
        "the run never waited for the load"
    );
    scheduler.run_of(id).expect("the run")
}

/// `due` failed with the cut-off error, with one FINISHED event, and
/// `scheduler` gave its places back and keeps no claim.
async fn assert_cut_off(store: &dyn Storage, scheduler: &Scheduler, due: &Task) {
    let task = finished(store, &due.id).await;
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error, Some(due.cut_off_error()));
    let event = PendingEvent {
        task_id: due.id.clone(),
        state: TaskState::Failed,
    };
    assert_eq!(store.pending_events().await.unwrap(), [event]);
    idle(scheduler).await;
    assert_eq!(scheduler.admission().in_flight(), 0);
    assert_eq!(scheduler.claims().waiting_to_give_back(), []);
}

#[tokio::test]
async fn a_run_stopped_by_its_end_time_ends_expired_whatever_it_came_to_unless_its_claim_is_lost() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let ends = [
        RunEnd::Done { stopped_by: None },
        RunEnd::Done {
            stopped_by: Some("vit".parse::<StepName>().unwrap()),
        },
        RunEnd::Failed(TaskError::inference("broken")),
        RunEnd::Cancelled,
    ];
    for (n, end) in ends.into_iter().enumerate() {
        for lost in [true, false] {
            let id = format!("{n}-{lost}");
            plant_due(store.as_ref(), &live, &folders, &id, "classify", FAR).await;
            hold(store.as_ref(), &id, "t").await.unwrap();
            let task = store.get_task(&id).await.unwrap().unwrap();
            let held = scheduler.hold_claim(&id, "t", Instant::now());
            let lease = &held.lease;
            assert!(lease.stop(StopCause::Expired));
            assert!(!lease.stop(StopCause::Cancelled), "the first cause stays");
            if lost {
                lease.lose();
            }
            let run = scheduler.task_run(Arc::clone(&live), &task, lease.fence(), &lease.cancel);
            scheduler.finish(lease, &run, end.clone()).await.unwrap();

            let after = store.get_task(&id).await.unwrap().unwrap();
            if lost {
                assert_eq!(after, task, "{end:?}");
            } else {
                assert_eq!(after.state, TaskState::Failed, "{end:?}");
                assert_eq!(after.error, Some(task.cut_off_error()), "{end:?}");
            }
        }
    }
}

/// What a judge's run waits for when it is stopped.
#[derive(Debug, Clone, Copy, PartialEq)]
enum JudgeWait {
    /// The model of its second stage.
    Load,
    /// A read of the database.
    Read,
}

#[tokio::test]
async fn a_judge_stopped_whatever_it_waits_for_ends_at_once() {
    let second = "[models.second]\narchitecture = \"bert\"\npath = \"{models}/bert\"\n\
                  id2label = { 0 = \"ok\", 1 = \"toxic\" }\n";
    let held = HeldLoad::new("second");
    let (live, folders) = held_live(&format!("{second}{JUDGED}"), &held);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for wait in [JudgeWait::Load, JudgeWait::Read] {
            for cause in [StopCause::Expired, StopCause::Cancelled] {
                let case = format!("{}, {wait:?}, {cause:?}", scratch.name());
                let secret = watched_secret(Arc::clone(&store), "1").await;
                let (held_store, gate) = stalled(scratch.store(), false);
                let scheduler =
                    scheduler(held_store, &live, &folders, NODE, LONG).with_max_concurrent(1, 1);
                let scheduler = judging(scheduler, secret);
                let id = format!("{wait:?}-{cause:?}");
                let policy = screened_by(&live, &["bert", "second"]);
                plant_pinned_judge(store.as_ref(), &id, &policy, None).await;
                let due = store.get_task(&id).await.unwrap().unwrap();
                let missed = misses(&live);
                if wait == JudgeWait::Read {
                    // The line reads none for a task whose models are free.
                    gate.hold_call("results");
                }
                assert_eq!(scheduler.pass().await, [id.as_str()], "{case}");
                let run = scheduler.run_of(&id).expect("the run");
                match wait {
                    JudgeWait::Load => {
                        while result_states(store.as_ref(), &id).await.is_empty() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        assert!(
                            until(HALF_A_MINUTE, || held.held() == 1).await,
                            "{case}: it never loaded"
                        );
                    }
                    JudgeWait::Read => {}
                }
                assert_eq!(scheduler.run_slots().snapshot().both(), (1, 1), "{case}");
                if cause == StopCause::Cancelled {
                    assert!(store.request_cancel(&id).await.unwrap().is_stored());
                }
                assert!(run.stop(cause), "{case}");

                // What it waits for never comes.
                idle(&scheduler).await;
                let task = store.get_task(&id).await.unwrap().unwrap();
                if cause == StopCause::Expired {
                    assert_eq!(task.state, TaskState::Failed, "{case}");
                    assert_eq!(task.error, Some(due.cut_off_error()), "{case}");
                    assert_eq!(misses(&live), missed + 1, "{case}");
                } else {
                    assert_eq!(task.state, TaskState::Cancelled, "{case}");
                    assert_eq!(misses(&live), missed, "{case}");
                }
                assert!(store.judgement(&id).await.unwrap().is_none(), "{case}");
                gate.release_call();
                if wait == JudgeWait::Load {
                    let screens = result_states(store.as_ref(), &id).await;
                    let finished = BTreeMap::from([("bert".to_string(), StepState::Done)]);
                    assert_eq!(screens, finished, "{case}");
                }
                assert_eq!(scheduler.run_slots().snapshot().both(), (1, 0), "{case}");
            }
        }
    })
    .await;
    held.release();
}

#[tokio::test]
async fn a_task_whose_end_time_passes_while_a_model_loads_fails_and_keeps_its_finished_step() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let held = HeldLoad::new("alpha");
        let (live, folders) = held_live(ORDERED, &held);
        let store = scratch.store();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let due = plant_due(store.as_ref(), &live, &folders, "loading", "ordered", FAR).await;
        let run = loading(&scheduler, &held, "loading").await;
        assert!(run.stop(StopCause::Expired));

        // The load is still held.
        assert_cut_off(store.as_ref(), &scheduler, &due).await;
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
async fn a_task_taken_as_its_end_time_passes_fails_and_runs_no_model() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let held = HeldLoad::new("vit");
        let (live, folders) = held_live(CLASSIFY, &held);
        let store = scratch.store();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let due = plant_due(store.as_ref(), &live, &folders, "late", "classify", FAR).await;
        hold(store.as_ref(), "late", "t").await.unwrap();
        let claim = Claim {
            token: "t".into(),
            claimed_at: Instant::now(),
            freed: Freed::given_back(Place::Any),
            ends_in: Some(Duration::ZERO),
        };
        let class = WorkClass::Interactive;
        scheduler.run_or_give_back("late", class, None, claim, Start::unlimited());

        assert_cut_off(store.as_ref(), &scheduler, &due).await;
        assert_eq!(held.held(), 0, "{}", scratch.name());
        assert!(result_states(store.as_ref(), "late").await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn an_end_time_does_nothing_once_its_run_ended_also_to_a_later_run_of_the_task() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let scheduler = scheduler(scratch.store(), &live, &folders, NODE, LONG);
    // No await until the claim is let go: its timer can't fire before.
    let left = Duration::from_millis(100);
    let mut ended = scheduler.hold_claim("quick", "ended", Instant::now());
    ended.end_after(left);
    let earlier = Arc::clone(&ended.lease);
    drop(ended);
    let later = scheduler.hold_claim("quick", "later", Instant::now());
    tokio::time::sleep(left * 5).await;
    assert_eq!(earlier.stop_cause(), None);
    assert_eq!(later.lease.stop_cause(), None);
}

#[tokio::test]
async fn a_run_whose_claim_is_lost_before_the_end_time_writes_nothing() {
    // The run learns of the loss before its end time, or not at all.
    for told in [true, false] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let held = HeldLoad::new("vit");
            let (live, folders) = held_live(CLASSIFY, &held);
            let store = scratch.store();
            let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
            let id = if told { "told" } else { "untold" };
            plant_due(store.as_ref(), &live, &folders, id, "classify", FAR).await;
            let run = loading(&scheduler, &held, id).await;
            take_over(scratch, id).await;
            if told {
                scheduler.claims().renew().await;
            }
            assert_eq!(run.stop(StopCause::Expired), !told);
            idle(&scheduler).await;

            let cause = if told {
                StopCause::Lost
            } else {
                StopCause::Expired
            };
            let name = scratch.name();
            assert_eq!(run.stop_cause(), Some(cause), "{id} on {name}");
            let task = store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Processing, "{id} on {name}");
            assert_eq!(task.error, None);
            let states = result_states(store.as_ref(), id).await;
            assert!(
                states.values().all(|state| *state == StepState::Running),
                "{id} on {name}: {states:?}"
            );
            assert!(store.pending_events().await.unwrap().is_empty());
            let holder = scratch.lease(id).await.0;
            assert_eq!(holder.as_deref(), Some("main:node-b/process-1"));
            assert_eq!(scheduler.admission().in_flight(), 0);
            held.release();
        })
        .await;
    }
}

#[tokio::test]
async fn a_run_whose_results_fail_to_store_at_its_end_time_ends_with_the_cut_off_error() {
    let scratch = Scratch::sqlite().await;
    let held = HeldLoad::new("vit");
    let (live, folders) = held_live(CLASSIFY, &held);
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    // The step is marked running; nothing after that is stored.
    gate.fail_call("write_batch", 1, usize::MAX);
    let due = plant_due(inner.as_ref(), &live, &folders, "broken", "classify", FAR).await;
    let run = loading(&scheduler, &held, "broken").await;
    assert!(run.stop(StopCause::Expired));

    assert_cut_off(inner.as_ref(), &scheduler, &due).await;
    held.release();
}

#[tokio::test]
async fn an_overdue_run_whose_finish_failed_on_every_try_ends_in_the_next_clean_up() {
    let scratch = Scratch::sqlite().await;
    let held = HeldLoad::new("vit");
    let (live, folders) = held_live(CLASSIFY, &held);
    let inner = scratch.store();
    // As many as one run tries.
    let store = FailFinish::new(Arc::clone(&inner), 3);
    let failures = Arc::clone(&store.failures);
    let scheduler = scheduler(Arc::new(store), &live, &folders, NODE, LONG);
    let due = plant_due(inner.as_ref(), &live, &folders, "unlucky", "classify", FAR).await;
    let run = loading(&scheduler, &held, "unlucky").await;
    let second = Duration::from_secs(1);
    scratch.pass_deadline("unlucky", second).await;
    assert!(run.stop(StopCause::Expired));
    idle(&scheduler).await;
    assert_eq!(failures.load(std::sync::atomic::Ordering::SeqCst), 0);
    let given_back = inner.get_task("unlucky").await.unwrap().unwrap();
    assert_eq!(given_back.state, TaskState::Queued);

    scheduler.clean_up_once().await;
    let task = finished(inner.as_ref(), &due.id).await;
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.error.unwrap().kind, ErrorKind::WaitExpired);
    assert_eq!(inner.count_pending_events().await.unwrap(), 1);
    held.release();
}

#[tokio::test]
async fn waiting_work_past_its_end_time_ends_in_a_clean_up_whatever_this_main_lacks() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (theirs, _their_folders) = tiny_with_webhooks();
        let (ours, folders) = TinyLive::new(WITHOUT_VIT).with_webhooks().into_shared();
        let (store, gate) = stalled(scratch.store(), true);
        // No slot is free, and a clean-up that read a plan would wait for good.
        let scheduler =
            scheduler(Arc::clone(&store), &ours, &folders, NODE, LONG).with_max_concurrent(1, 1);
        let _busy = scheduler.run_slots().taken_for(WorkClass::Interactive);
        gate.hold_call("revision");
        plant(store.as_ref(), &theirs, &folders, "model", None, None).await;
        plant(
            store.as_ref(),
            &theirs,
            &folders,
            "tied",
            None,
            Some(OTHER_NODE),
        )
        .await;
        plant_judge(store.as_ref(), "judge", Some("gone"), "policy-1", None).await;
        let ids = ["model", "tied", "judge"];
        let mut before = Vec::new();
        for id in ids {
            scratch.pass_deadline(id, Duration::from_secs(1)).await;
            before.push(store.get_task(id).await.unwrap().unwrap());
        }

        let clean_up = tokio::time::timeout(HALF_A_MINUTE, scheduler.clean_up_once());
        clean_up.await.expect("the clean-up read a plan");
        for due in before {
            let task = finished(store.as_ref(), &due.id).await;
            assert_eq!(task.state, TaskState::Failed, "{}", due.id);
            assert_eq!(task.error, Some(due.waited_out_error()), "{}", due.id);
            assert!(result_states(store.as_ref(), &due.id).await.is_empty());
        }
        scheduler.clean_up_once().await;
        assert_eq!(store.count_pending_events().await.unwrap(), 3);
    })
    .await;
}

#[tokio::test]
async fn an_end_time_counts_as_missed_only_where_its_failure_is_written_for_a_judge_here() {
    let held = HeldLoad::new("bert");
    let (live, folders) = held_live(JUDGED, &held);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let secret = watched_secret(Arc::clone(&store), "1").await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let scheduler = judging(scheduler, secret);
        let before = misses(&live);
        let policy = screened_by(&live, &["bert"]);

        // Another main finishes the task.
        plant_pinned_judge(store.as_ref(), "lost", &policy, None).await;
        let run = loading(&scheduler, &held, "lost").await;
        take_over(scratch, "lost").await;
        assert!(run.stop(StopCause::Expired));
        idle(&scheduler).await;
        let lost = store.get_task("lost").await.unwrap().unwrap();
        assert!(!lost.state.is_terminal(), "{}", scratch.name());
        assert_eq!(misses(&live), before, "{}", scratch.name());

        // A cancel this run hasn't learnt of was stored first.
        plant_pinned_judge(store.as_ref(), "cancelled", &policy, None).await;
        assert_eq!(scheduler.pass().await, ["cancelled"]);
        let run = scheduler.run_of("cancelled").expect("the run");
        assert!(store.request_cancel("cancelled").await.unwrap().is_stored());
        assert!(run.stop(StopCause::Expired));
        let cancelled = finished(store.as_ref(), "cancelled").await;
        assert_eq!(cancelled.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(misses(&live), before, "{}", scratch.name());

        // Nor for a judge that isn't here.
        plant_judge(store.as_ref(), "elsewhere", Some("gone"), "policy-1", None).await;
        scratch
            .pass_deadline("elsewhere", Duration::from_secs(1))
            .await;
        scheduler.clean_up_once().await;
        let task = finished(store.as_ref(), "elsewhere").await;
        assert_eq!(task.error.unwrap().kind, ErrorKind::Timeout);
        assert_eq!(misses(&live), before, "{}", scratch.name());

        plant_pinned_judge(store.as_ref(), "here", &policy, None).await;
        scratch.pass_deadline("here", Duration::from_secs(1)).await;
        scheduler.clean_up_once().await;
        assert_eq!(misses(&live), before + 1, "{}", scratch.name());
    })
    .await;
    held.release();
}

#[tokio::test]
async fn a_task_that_expires_waiting_or_running_counts_once_at_its_place() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (live, folders) = tiny("");
        let store = scratch.store();
        let scheduler = settled(Arc::clone(&store), &live, &folders, NODE);
        let expired = || scheduler.services.metrics().expired.snapshot();
        let counts = |any, main| [(vec!["any"], any), (vec!["main"], main)];
        assert_eq!(expired(), counts(0, 0), "{name}");

        // It waited.
        plant(store.as_ref(), &live, &folders, "waited", None, None).await;
        scratch
            .pass_deadline("waited", Duration::from_secs(1))
            .await;
        scheduler.clean_up_once().await;
        scheduler.clean_up_once().await;
        assert_eq!(expired(), counts(1, 0), "{name}");
        plant_judge(store.as_ref(), "judge", Some("gone"), "policy-1", None).await;
        scratch.pass_deadline("judge", Duration::from_secs(1)).await;
        scheduler.clean_up_once().await;
        assert_eq!(expired(), counts(1, 1), "{name}");

        // Its holder didn't stop it in time.
        let held = crashed();
        plant(store.as_ref(), &live, &folders, "held", Some(&held), None).await;
        scratch.pass_deadline("held", HALF_A_MINUTE * 2).await;
        scheduler.clean_up_once().await;
        let task = store.get_task("held").await.unwrap().unwrap();
        assert_eq!(task.error.unwrap().kind, ErrorKind::WaitExpired, "{name}");
        assert_eq!(expired(), counts(2, 1), "{name}");

        // Its run here ended with its timer, or else.
        for (id, expires, cancelled, lost, more) in [
            ("run", true, false, false, 1),
            ("cancelled", true, true, false, 0),
            ("lost", true, false, true, 0),
            ("failed", false, false, false, 0),
        ] {
            let before = expired()[0].1;
            plant_due(store.as_ref(), &live, &folders, id, "classify", FAR).await;
            hold(store.as_ref(), id, "t").await.unwrap();
            if cancelled {
                assert!(store.request_cancel(id).await.unwrap().is_stored());
            }
            let task = store.get_task(id).await.unwrap().unwrap();
            let held = scheduler.hold_claim(id, "t", Instant::now());
            let lease = &held.lease;
            if expires {
                assert!(lease.stop(StopCause::Expired));
            }
            if lost {
                lease.lose();
            }
            let run = scheduler.task_run(Arc::clone(&live), &task, lease.fence(), &lease.cancel);
            let end = RunEnd::Failed(TaskError::inference("broken"));
            scheduler.finish(lease, &run, end).await.unwrap();
            assert_eq!(expired(), counts(before + more, 1), "{name}: {id}");
        }
    })
    .await;
}
