//! Deleting a subject while instances write the same records: its judge
//! tasks' runs, finishes, cancels and takeovers, judges accepted meanwhile,
//! another subject's judge over the same source, and a second delete.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::plan::PlanChoice;

use super::judge::{
    Reached, assert_failed_without_source, hold_second_screen, hold_start, joined, judging,
    judging_by, toml,
};
use super::{Call, Fleet, Hold, Instance, JUDGES, scratch_fleet_test, wait_until};
use crate::dto::DeletedSubject;
use crate::lifecycle::Engine;
use crate::submit::JudgeSubmission;
use crate::testing::store::Scratch;
use crate::testing::{ppm, secret};
use crate::tests::judge::{POLICY, expected, judgement, partial, pinned, submission};

/// The subject the tests delete, which [`submission`] asks about.
const KEY: &str = "user-1";

/// `toml` with the content cache on.
fn cached(toml: &str) -> String {
    format!("{toml}\n[cache]\n")
}

/// [`submission`] to the other judge, whose place a `profiles` task on the same
/// instance leaves free.
fn posts(request_id: &str, sources: &[&str]) -> JudgeSubmission {
    JudgeSubmission {
        judge: "posts".parse().unwrap(),
        ..submission(request_id, sources)
    }
}

/// [`posts`] about another subject.
fn of_another(request_id: &str, sources: &[&str]) -> JudgeSubmission {
    JudgeSubmission {
        subject_key: "user-2".to_string().try_into().unwrap(),
        ..posts(request_id, sources)
    }
}

/// An image `instance` has classified.
async fn source(fleet: &Fleet, instance: &Instance<Engine>) -> String {
    let plan = PlanChoice::Named("classify".into());
    let id = instance.classify(plan, ppm(8, 8, 1)).await;
    assert_eq!(fleet.finished(&id).await.state, TaskState::Completed);
    instance.idle().await;
    id
}

/// A judge task `instance` has completed.
async fn judged(fleet: &Fleet, instance: &Instance<Engine>, asked: JudgeSubmission) -> String {
    let id = instance.judge(asked).await.unwrap();
    let task = fleet.finished(&id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    instance.idle().await;
    id
}

/// Holds `instance`'s next fence of a subject.
fn hold_fence(instance: &Instance<Engine>) -> Hold {
    instance.hold_storage(1, |call| matches!(call, Call::FenceSubject(_)))
}

/// Holds the second fence `instance` sends from now on: the last look of a
/// call that finds nothing new.
fn hold_last_look(instance: &Instance<Engine>) -> Hold {
    let fences = AtomicUsize::new(0);
    instance.hold_storage(1, move |call| {
        matches!(call, Call::FenceSubject(_)) && fences.fetch_add(1, Ordering::SeqCst) == 1
    })
}

/// Holds `instance`'s next delete of the task `id`.
fn hold_delete(instance: &Instance<Engine>, id: &str) -> Hold {
    let id = id.to_string();
    instance.hold_storage(
        1,
        move |call| matches!(call, Call::DeleteTask(task, _) if *task == id),
    )
}

/// `deleted` are `tasks` and `sources`, and nothing was left.
fn assert_deleted(deleted: &DeletedSubject, tasks: &[&str], sources: &[&str], case: &str) {
    let set = |ids: &[String]| ids.iter().cloned().collect::<BTreeSet<_>>();
    let expected = |ids: &[&str]| ids.iter().map(ToString::to_string).collect();
    assert_eq!(set(&deleted.task_ids), expected(tasks), "{case}");
    assert_eq!(set(&deleted.source_ids), expected(sources), "{case}");
    assert!(!deleted.more, "{case}");
}

/// Of each of `ids` a tombstone nobody holds is left, and no row of another
/// table: no result, input, ref, judgement, sample or event.
async fn assert_only_tombstones(scratch: &Scratch, ids: &[&str], case: &str) {
    let (store, dump) = (scratch.store(), scratch.dump().await);
    for id in ids {
        let task = store.get_task(id).await.unwrap().expect("the tombstone");
        assert_eq!(task.state, TaskState::Deleted, "{case}");
        assert_eq!(scratch.lease(id).await, (None, false), "{case}: its claim");
        let tables: Vec<String> = dump.rows_with(id).tables.into_keys().collect();
        assert_eq!(tables, ["tasks"], "{case}: the tables with rows of {id}");
    }
}

/// How many results the caches hold.
async fn cached_rows(scratch: &Scratch) -> usize {
    let dump = scratch.dump().await;
    dump.tables["cache"].len() + dump.tables["url_cache"].len()
}

/// Whether a FINISHED event of the task `id` waits to be delivered.
async fn has_event(fleet: &Fleet, id: &str) -> bool {
    let events = fleet.store.pending_events().await.unwrap();
    events.iter().any(|event| event.task_id == id)
}

/// Which of the delete's write and the other one is stored first, both being
/// held until then.
#[derive(Debug, Clone, Copy, PartialEq)]
enum First {
    Delete,
    Other,
    /// Both writes go at once.
    Neither,
}

impl First {
    const ALL: [Self; 3] = [Self::Delete, Self::Other, Self::Neither];
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_a_run_still_writes_lands_after_the_fence_of_its_own_or_another_instance() {
    /// Where the run stands, and the call that holds it there.
    type Point = (&'static str, fn(&Call) -> bool);
    let points: [Point; 4] = [
        ("screening", |call| matches!(call, Call::WriteBatch(..))),
        ("caching a screen", |call| {
            matches!(call, Call::CacheStore(..))
        }),
        ("before the copies", |call| {
            matches!(call, Call::TaskRefs(_))
        }),
        ("finishing", |call| matches!(call, Call::FinishTask(..))),
    ];
    scratch_fleet_test(async |fleet, scratch| {
        // The default lease: no renewal tells a of the fence in time.
        let a = judging(fleet, "a", &cached(JUDGES)).await;
        let b = judging(fleet, "b", &cached(JUDGES)).await;
        for caller in [&a, &b] {
            for (point, matches) in points {
                let case = format!("{}, {point}, by {}", fleet.backend, caller.who);
                let source = source(fleet, &a).await;
                let held = a.hold_storage(1, matches);
                let id = a.judge(submission(&case, &[&source])).await.unwrap();
                held.entered("a's run gets that far").await;
                assert!(cached_rows(scratch).await > 0, "{case}");

                let deleted = caller.delete_subject(KEY).await;
                assert_deleted(&deleted, &[&id], &[&source], &case);
                let left = scratch.dump().await;
                held.release();
                a.idle().await;
                b.idle().await;

                assert!(scratch.dump().await == left, "{case}: a row changed");
                assert_only_tombstones(scratch, &[&id, &source], &case).await;
                assert_eq!(cached_rows(scratch).await, 0, "{case}");
                assert_eq!(fleet.log.finishes(&id), 0, "{case}");
                assert_eq!(fleet.log.finished(&id), [], "{case}");
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_on_another_instance_stops_at_its_next_renewal_after_the_fence() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let b = judging(fleet, "b", &toml()).await;
        let _second = hold_second_screen(&a);
        let id = a.judge(submission("r", &[])).await.unwrap();
        wait_until("a stores a screen", async || {
            fleet.log.batches("a", &id) == 1
        })
        .await;

        assert_deleted(&b.delete_subject(KEY).await, &[&id], &[], backend);
        // The held write is never let go: only a stop ends the run.
        wait_until("a's run stops", async || a.runs() == 0).await;
        a.idle().await;
        b.idle().await;
        assert_only_tombstones(scratch, &[&id], backend).await;
        assert_eq!(fleet.log.finished(&id), [], "{backend}");
    })
    .await;
}

/// How a judge's run ends as its subject is deleted.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ending {
    Completed,
    Cancelled,
    /// Its deadline passed.
    Expired,
}

impl Ending {
    /// Starts a judge on `a` whose run is held as it writes this end.
    async fn reach(self, a: &Instance<Engine>, request_id: &str) -> (String, Hold) {
        let state = match self {
            Self::Completed => TaskState::Completed,
            Self::Cancelled => TaskState::Cancelled,
            Self::Expired => TaskState::Failed,
        };
        let finish = a.hold_storage(
            1,
            move |call| matches!(call, Call::FinishTask(_, end, _) if *end == state),
        );
        let screen = (self != Self::Completed)
            .then(|| a.hold_storage(1, |call| matches!(call, Call::WriteBatch(..))));
        let asked = JudgeSubmission {
            deadline_seconds: (self == Self::Expired).then_some(1),
            ..submission(request_id, &[])
        };
        let id = a.judge(asked).await.unwrap();
        if let (Self::Cancelled, Some(screen)) = (self, &screen) {
            screen.entered("a stores a screen").await;
            a.cancel(&id).await;
        }
        finish.entered("a finishes the task").await;
        if let Some(screen) = screen {
            // A deadline may pass before the run gets to its first screen.
            screen.open();
        }
        (id, finish)
    }
}

/// Runs a fence and the write of `ending` in every order, the fence sent by
/// the instance that runs the task and by another.
async fn race_the_fence(fleet: &Fleet, scratch: &Scratch, ending: Ending) {
    let a = judging(fleet, "a", JUDGES).await;
    let b = judging(fleet, "b", JUDGES).await;
    for caller in [&a, &b] {
        for first in First::ALL {
            let who = caller.who;
            let case = format!("{}, {ending:?}, by {who}, first: {first:?}", fleet.backend);
            let (id, finish) = ending.reach(&a, &case).await;
            let fence = hold_fence(caller);
            let delete = hold_delete(caller, &id);
            let call = caller.spawn_delete_subject(KEY);
            fence.entered("the call fences the subject").await;
            match first {
                First::Delete => {
                    fence.release();
                    // The tombstone still has its data when the finish comes.
                    delete.entered("the call deletes the task").await;
                    finish.release();
                    let refused = |call: &Call| matches!(call, Call::FinishTask(task, _, false) if *task == id);
                    wait_until("the finish is refused", async || {
                        fleet.log.count(|_, call| refused(call)) == 1
                    })
                    .await;
                }
                First::Other => {
                    let webhook = a.hold_finished_webhook();
                    finish.release();
                    webhook.entered("a sends the FINISHED webhook").await;
                    let stored = fleet.store.judgement(&id).await.unwrap();
                    assert_eq!(stored.is_some(), ending == Ending::Completed, "{case}");
                    assert!(has_event(fleet, &id).await, "{case}");
                    fence.release();
                    delete.entered("the call deletes the task").await;
                    webhook.release();
                }
                First::Neither => {
                    fence.release();
                    finish.release();
                }
            }
            delete.release();
            let deleted = joined(call).await;
            a.idle().await;
            b.idle().await;

            assert_deleted(&deleted, &[&id], &[], &case);
            assert_only_tombstones(scratch, &[&id], &case).await;
            let finishes = fleet.log.finishes(&id);
            match first {
                First::Delete => assert_eq!(finishes, 0, "{case}"),
                First::Other => assert_eq!(finishes, 1, "{case}"),
                First::Neither => {}
            }
            assert!(fleet.log.finished(&id).len() <= finishes, "{case}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finish_and_the_fence_at_the_same_moment_leave_a_tombstone() {
    scratch_fleet_test(async |fleet, scratch| {
        race_the_fence(fleet, scratch, Ending::Completed).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_cancelled_or_overdue_judge_and_the_fence_leave_a_tombstone() {
    scratch_fleet_test(async |fleet, scratch| {
        race_the_fence(fleet, scratch, Ending::Cancelled).await;
        race_the_fence(fleet, scratch, Ending::Expired).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_through_another_instance_and_the_fence_leave_a_tombstone() {
    scratch_fleet_test(async |fleet, scratch| {
        let a = judging(fleet, "a", JUDGES).await;
        let b = judging(fleet, "b", JUDGES).await;
        for first in First::ALL {
            let case = format!("{}, first: {first:?}", fleet.backend);
            let screen = hold_second_screen(&a);
            let id = a.judge(submission(&case, &[])).await.unwrap();
            screen.entered("a stores its second screen").await;
            let request = b.hold_storage(1, |call| matches!(call, Call::RequestCancel(..)));
            let cancel = b.spawn_cancel(&id);
            request.entered("b stores the cancel").await;
            let fence = hold_fence(&a);
            let call = a.spawn_delete_subject(KEY);
            fence.entered("a fences the subject").await;
            let deleted = match first {
                First::Delete => {
                    fence.release();
                    let deleted = joined(call).await;
                    request.release();
                    joined(cancel).await;
                    deleted
                }
                First::Other => {
                    request.release();
                    joined(cancel).await;
                    fence.release();
                    joined(call).await
                }
                First::Neither => {
                    request.release();
                    fence.release();
                    joined(cancel).await;
                    joined(call).await
                }
            };
            screen.open();
            a.idle().await;
            b.idle().await;

            assert_deleted(&deleted, &[&id], &[], &case);
            assert_only_tombstones(scratch, &[&id], &case).await;
            assert_eq!(fleet.log.finished(&id), [], "{case}");
            let requested = Call::RequestCancel(id.clone(), true);
            let requested = fleet.log.count(|_, call| *call == requested);
            match first {
                First::Delete => assert_eq!(requested, 0, "{case}"),
                First::Other => assert_eq!(requested, 1, "{case}"),
                First::Neither => {}
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_created_as_its_source_goes_with_another_subject_gets_no_copy() {
    scratch_fleet_test(async |fleet, scratch| {
        let a = judging(fleet, "a", JUDGES).await;
        let b = judging(fleet, "b", JUDGES).await;
        for first in First::ALL {
            let case = format!("{}, first: {first:?}", fleet.backend);
            let source = source(fleet, &a).await;
            let gone = judged(fleet, &a, submission(&case, &[&source])).await;

            let start = hold_start(&b);
            let create = b.hold_storage(1, |call| matches!(call, Call::CreateTask(..)));
            let other = b.spawn_judge(of_another(&format!("other, {case}"), &[&source]));
            create.entered("b has read the source").await;
            let delete = hold_delete(&a, &source);
            let call = a.spawn_delete_subject(KEY);
            delete.entered("a deletes the source").await;
            let (deleted, other) = match first {
                First::Delete => {
                    delete.release();
                    let deleted = joined(call).await;
                    create.release();
                    (deleted, joined(other).await)
                }
                First::Other => {
                    create.release();
                    let other = joined(other).await;
                    let id = &other.as_ref().unwrap().id;
                    let refs = fleet.store.task_refs(id).await.unwrap();
                    assert!(refs[0].copy.is_some(), "{case}");
                    delete.release();
                    (joined(call).await, other)
                }
                First::Neither => {
                    delete.release();
                    create.release();
                    (joined(call).await, joined(other).await)
                }
            };
            let other = other.unwrap().id;
            assert_deleted(&deleted, &[&gone], &[&source], &case);
            start.entered("b runs its judge").await;
            let refs = fleet.store.task_refs(&other).await.unwrap();
            assert_eq!(refs.len(), 1, "{case}");
            assert_eq!(refs[0].source_id, source, "{case}");
            assert!(refs[0].copy.is_none(), "{case}");

            start.release();
            assert_failed_without_source(&fleet.finished(&other).await, &case);
            a.idle().await;
            b.idle().await;
            assert_only_tombstones(scratch, &[&gone], &case).await;
            assert_eq!(fleet.task(&source).await.state, TaskState::Deleted);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_subjects_judge_running_on_a_source_that_goes_treats_it_as_missing() {
    scratch_fleet_test(async |fleet, scratch| {
        for policy in [POLICY.to_string(), partial()] {
            let a = judging_by(fleet, "a", JUDGES, &policy).await;
            let b = judging_by(fleet, "b", JUDGES, &policy).await;
            for reached in Reached::ALL {
                let fails = policy == POLICY;
                let case = format!("{}, {reached:?}, fails: {fails}", fleet.backend);
                let source = source(fleet, &a).await;
                let gone = judged(fleet, &a, submission(&case, &[&source])).await;
                let held = reached.hold(&b);
                let asked = of_another(&format!("other, {case}"), &[&source]);
                let other = b.judge(asked).await.unwrap();
                held.entered("b's run gets that far").await;
                let deleted = if reached == Reached::Racing {
                    let delete = hold_delete(&a, &source);
                    let call = a.spawn_delete_subject(KEY);
                    delete.entered("a deletes the source").await;
                    held.release();
                    delete.release();
                    joined(call).await
                } else {
                    let deleted = a.delete_subject(KEY).await;
                    held.release();
                    deleted
                };
                fleet.finished(&other).await;
                a.idle().await;
                b.idle().await;

                assert_deleted(&deleted, &[&gone], &[&source], &case);
                assert_only_tombstones(scratch, &[&gone], &case).await;
                reached
                    .assert_judged_without_source(fleet, &b, &other, &case)
                    .await;
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_of_the_subject_accepted_during_the_call_goes_and_one_after_it_stays() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", JUDGES).await;
        let b = judging(fleet, "b", JUDGES).await;

        for last_look in [false, true] {
            let case = format!("{backend}, last look: {last_look}");
            let first = judged(fleet, &a, submission(&case, &[])).await;
            let held = if last_look {
                hold_last_look(&a)
            } else {
                hold_delete(&a, &first)
            };
            let call = a.spawn_delete_subject(KEY);
            held.entered("a has fenced the subject once").await;
            let start = hold_start(&b);
            let later = b.judge(posts(&format!("later, {case}"), &[])).await;
            let later = later.unwrap();
            start.entered("b runs the later judge").await;
            held.release();
            let deleted = joined(call).await;
            start.release();
            a.idle().await;
            b.idle().await;
            assert_deleted(&deleted, &[&first, &later], &[], &case);
            assert_only_tombstones(scratch, &[&first, &later], &case).await;
            assert_eq!(fleet.log.finished(&later), [], "{case}");
        }

        // Created as the last look is taken, it goes whole or stays whole.
        let first = judged(fleet, &a, submission("first", &[])).await;
        let look = hold_last_look(&a);
        let call = a.spawn_delete_subject(KEY);
        look.entered("a looks for the last time").await;
        let create = b.hold_storage(1, |call| matches!(call, Call::CreateTask(..)));
        let racing = b.spawn_judge(posts("racing", &[]));
        create.entered("b stores a judge").await;
        look.release();
        create.release();
        let racing = joined(racing).await.unwrap().id;
        let deleted = joined(call).await;
        a.idle().await;
        b.idle().await;
        if deleted.task_ids.contains(&racing) {
            assert_deleted(&deleted, &[&first, &racing], &[], backend);
        } else {
            assert_deleted(&deleted, &[&first], &[], backend);
            assert_eq!(fleet.task(&racing).await.state, TaskState::Completed);
            let deleted = a.delete_subject(KEY).await;
            assert_deleted(&deleted, &[&racing], &[], backend);
        }
        assert_only_tombstones(scratch, &[&first, &racing], backend).await;

        let after = judged(fleet, &b, posts("after", &[])).await;
        let policy = pinned(b.engine());
        let expected = expected(&*fleet.store, &after, &policy, &secret("1")).await;
        assert!(judgement(&*fleet.store, &after).await == expected);
        assert_eq!(fleet.log.finished(&after), [("b", TaskState::Completed)]);
        assert_deleted(&a.delete_subject(KEY).await, &[&after], &[], backend);
        assert_only_tombstones(scratch, &[&after], backend).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_of_a_crashed_run_and_the_fence_leave_nothing_to_run() {
    scratch_fleet_test(async |fleet, scratch| {
        for first in First::ALL {
            let case = format!("{}, first: {first:?}", fleet.backend);
            let toml = cached(&toml());
            let a = judging(fleet, "a", &toml).await;
            let b = judging(fleet, "b", &toml).await;
            // Doesn't look for tasks until the end.
            let c = judging(fleet, "c", &toml).await;
            let source = source(fleet, &a).await;
            let second = hold_second_screen(&a);
            let id = a.judge(submission(&case, &[&source])).await.unwrap();
            second.entered("a stores its second screen").await;
            a.crash();

            let claim = b.hold_storage(1, |call| matches!(call, Call::Claim(..)));
            let start = hold_start(&b);
            let recovering = b.spawn(|e| async move { e.recover().await.unwrap() });
            claim.entered("b takes the task over").await;
            let fence = hold_fence(&c);
            let call = c.spawn_delete_subject(KEY);
            fence.entered("c fences the subject").await;
            let deleted = match first {
                First::Delete => {
                    fence.release();
                    let deleted = joined(call).await;
                    claim.release();
                    deleted
                }
                First::Other => {
                    claim.release();
                    start.entered("b runs the task").await;
                    fence.release();
                    joined(call).await
                }
                First::Neither => {
                    claim.release();
                    fence.release();
                    joined(call).await
                }
            };
            joined(recovering).await;
            start.open();
            b.idle().await;

            assert_deleted(&deleted, &[&id], &[&source], &case);
            let claims = fleet.log.claims("b", &id);
            match first {
                First::Delete => assert_eq!(claims, 0, "{case}"),
                First::Other => assert_eq!(claims, 1, "{case}"),
                First::Neither => {}
            }
            // Longer than the crashed run's lease and b's next looks.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert_eq!(c.recover().await, 0, "{case}");
            assert_eq!(fleet.log.claims("b", &id), claims, "{case}");
            assert_eq!(b.runs(), 0, "{case}");
            assert_eq!(fleet.log.finished(&id), [], "{case}");
            assert_only_tombstones(scratch, &[&id, &source], &case).await;
            assert_eq!(cached_rows(scratch).await, 0, "{case}");
        }
    })
    .await;
}

/// Where two deletes of one subject meet.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Meeting {
    Fences,
    SourceDeletes,
    /// One runs from its start to its end between the other's delete of the
    /// source and that of the task.
    Within,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_calls_for_one_subject_at_once_both_succeed_and_leave_nothing() {
    scratch_fleet_test(async |fleet, scratch| {
        let a = judging(fleet, "a", JUDGES).await;
        let b = judging(fleet, "b", JUDGES).await;
        for meeting in [Meeting::Fences, Meeting::SourceDeletes, Meeting::Within] {
            let case = format!("{}, {meeting:?}", fleet.backend);
            let source = source(fleet, &a).await;
            let ended = judged(fleet, &a, submission(&case, &[&source])).await;
            let screen = hold_second_screen(&a);
            let asked = submission(&format!("running, {case}"), &[&source]);
            let running = a.judge(asked).await.unwrap();
            screen.entered("a stores its second screen").await;

            let calls = if meeting == Meeting::Within {
                let first_task = a.hold_storage(1, {
                    let source = source.clone();
                    move |call| matches!(call, Call::DeleteTask(task, _) if *task != source)
                });
                let call = a.spawn_delete_subject(KEY);
                first_task.entered("a has deleted the source").await;
                let within = b.delete_subject(KEY).await;
                first_task.release();
                [joined(call).await, within]
            } else {
                let hold = |instance: &Instance<Engine>| match meeting {
                    Meeting::Fences => hold_fence(instance),
                    _ => hold_delete(instance, &source),
                };
                let holds = [hold(&a), hold(&b)];
                let calls = [a.spawn_delete_subject(KEY), b.spawn_delete_subject(KEY)];
                for held in &holds {
                    held.entered("both calls get that far").await;
                }
                for held in &holds {
                    held.release();
                }
                let [on_a, on_b] = calls;
                [joined(on_a).await, joined(on_b).await]
            };
            screen.open();
            a.idle().await;
            b.idle().await;

            let [on_a, on_b] = calls;
            let both = DeletedSubject {
                task_ids: [on_a.task_ids, on_b.task_ids].concat(),
                source_ids: [on_a.source_ids, on_b.source_ids].concat(),
                more: on_a.more || on_b.more,
                earlier_secret_tasks: on_a.earlier_secret_tasks + on_b.earlier_secret_tasks,
            };
            assert_deleted(&both, &[&ended, &running], &[&source], &case);
            assert_only_tombstones(scratch, &[&ended, &running, &source], &case).await;
            let again = b.delete_subject(KEY).await;
            assert_eq!(again, DeletedSubject::default(), "{case}");
            assert_eq!(fleet.log.finished(&running), [], "{case}");
        }
    })
    .await;
}
