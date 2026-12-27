//! Judge tasks between instances, their flows inside each other's open
//! windows: takeovers, deadlines, cancels, limits, a deleted source and a
//! replaced subject secret.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::subject::ReadState;
use apollo_domain::task::{StepState, Task, TaskKind, WorkClass};
use apollo_domain::{ErrorKind, TaskState};
use apollo_policy::OnMissing;

use super::{
    Call, Fleet, Hold, Instance, JUDGES, LEASE, Origin, Reply, SHORT_LEASE, fleet_test,
    scratch_fleet_test, shared_fleet_test, wait_until,
};
use crate::Submitted;
use crate::error::{EngineError, Overload};
use crate::lifecycle::Engine;
use crate::submit::JudgeSubmission;
use crate::testing::config::CLASSIFY;
use crate::testing::{ppm, secret};
use crate::tests::judge::{
    POLICY, expected, judgement, partial, pinned, screened, screens, submission, unit, unreached,
    unread,
};

/// The `[app]` keys of [`one_of_each`].
const ONE_BULK_PLACE: &str =
    "[app]\nmax_concurrent = 2\nmax_concurrent_bulk = 1\nmax_pending_bulk = 1\n";

pub(super) fn toml() -> String {
    format!("{SHORT_LEASE}{JUDGES}")
}

/// Two tasks at once, one of them bulk work or a judge's, and room for one more
/// bulk task and one task of each judge.
fn one_of_each() -> String {
    let judges = toml().replace("max_queued = 8", "max_queued = 1");
    format!("{ONE_BULK_PLACE}{judges}")
}

/// [`toml`] without judges.
fn without_judges() -> String {
    format!("{SHORT_LEASE}{CLASSIFY}")
}

fn classify_plan() -> PlanChoice {
    PlanChoice::Named("classify".into())
}

/// `who` with the judges of `toml` under [`POLICY`] and the fleet's secret,
/// taking judges.
pub(super) async fn judging(fleet: &Fleet, who: &'static str, toml: &str) -> Instance<Engine> {
    judging_by(fleet, who, toml, POLICY).await
}

/// [`judging`] under `policy`.
pub(super) async fn judging_by(
    fleet: &Fleet, who: &'static str, toml: &str, policy: &str,
) -> Instance<Engine> {
    let policy = policy.to_string();
    let follow = move |config: &mut Config| follow(config, &policy);
    let instance = fleet.start_judging(who, toml, &secret("1"), follow).await;
    instance.takes_judges().await;
    instance
}

/// Every judge of `config` follows `policy`.
fn follow(config: &mut Config, policy: &str) {
    for judge in config.judges.values_mut() {
        judge.set_policy_text(policy);
    }
}

/// The tiny bert under the name `other`, also for the judges: what names `bert`
/// finds no model.
fn rename_bert(config: &mut Config) {
    let bert = config.models.remove("bert").unwrap();
    config.models.insert("other".into(), bert);
    follow(config, &POLICY.replace("\"bert\"", "\"other\""));
}

/// Holds `instance` before it stores its second screen from now on.
pub(super) fn hold_second_screen(instance: &Instance<Engine>) -> Hold {
    let batches = AtomicUsize::new(0);
    instance.hold_storage(1, move |call| {
        matches!(call, Call::WriteBatch(..)) && batches.fetch_add(1, Ordering::SeqCst) == 1
    })
}

/// Holds the start of `instance`'s next run, which has its slot by then.
pub(super) fn hold_start(instance: &Instance<Engine>) -> Hold {
    instance.hold_storage(1, |call| matches!(call, Call::TaskInput(_)))
}

/// A judge task that `a` leaves behind as it crashes with one of its two
/// screens stored.
async fn crash_mid_screening(fleet: &Fleet, a: Instance<Engine>, request_id: &str) -> String {
    let second = hold_second_screen(&a);
    let id = a.judge(submission(request_id, &[])).await.unwrap();
    second.entered("a stores its second screen").await;
    a.crash();
    assert_eq!(screens(&*fleet.store, &id).await.len(), 1);
    id
}

/// `id` ended once as `state`: one finish and one FINISHED webhook.
fn assert_ended_once(fleet: &Fleet, id: &str, state: TaskState, case: &str) {
    assert_eq!(fleet.log.finishes(id), 1, "{case}: finishes");
    let states: Vec<TaskState> = fleet.log.finished(id).into_iter().map(|f| f.1).collect();
    assert_eq!(states, [state], "{case}: FINISHED webhooks");
}

/// `task` failed for its deadline, as `due`, its unfinished row, gives it.
fn assert_expired(task: &Task, due: &Task, case: &str) {
    assert_eq!(task.state, TaskState::Failed, "{case}");
    assert_eq!(task.error, Some(due.deadline_error()), "{case}");
    let error = task.error.as_ref().unwrap();
    assert_eq!(error.kind, ErrorKind::Timeout, "{case}");
    let message = &error.message;
    assert!(
        message.ends_with("for judge `profiles` passed"),
        "{message}"
    );
}

/// Waits for a call another task of the test makes on an instance.
pub(super) async fn joined<T>(call: tokio::task::JoinHandle<T>) -> T {
    let ended = tokio::time::timeout(super::WAIT, call).await;
    ended.expect("the call never ended").unwrap()
}

/// What fills the bulk and the judges' limits of all instances.
struct Backlog {
    bulk: usize,
    tasks: Vec<String>,
    starts: Vec<Hold>,
}

impl Backlog {
    /// A bulk Classify on each of `instances`, which holds the only slot for
    /// such work before it starts; behind them wait one more and a task of each
    /// judge.
    async fn fill(instances: &[&Instance<Engine>], origin: &Origin) -> Self {
        let url = origin.url("/bulk.ppm");
        // Held before the first task is sent: one instance may take what another
        // stored while its line had the slot.
        let starts: Vec<_> = instances.iter().map(|on| hold_start(on)).collect();
        let mut tasks = Vec::new();
        for instance in instances {
            let bulk = instance.classify_url(&url, WorkClass::Bulk).await;
            tasks.push(bulk.unwrap());
        }
        for start in &starts {
            start.entered("a bulk task has its slot").await;
        }
        let first = instances[0];
        tasks.push(first.classify_url(&url, WorkClass::Bulk).await.unwrap());
        let bulk = tasks.len();
        for submission in Self::one_of_each_judge("backlog") {
            tasks.push(first.judge(submission).await.unwrap());
        }
        Self {
            bulk,
            tasks,
            starts,
        }
    }

    fn one_of_each_judge(request_id: &str) -> [JudgeSubmission; 2] {
        ["profiles", "posts"].map(|judge| JudgeSubmission {
            judge: judge.parse().unwrap(),
            ..submission(&format!("{request_id}-{judge}"), &[])
        })
    }

    async fn assert_full(instance: &Instance<Engine>, origin: &Origin) {
        let who = instance.who;
        let what = format!("{who} has counted what waits");
        wait_until(what, async || {
            instance.engine().lifecycle().load().bulk.slots_waiting >= 3
        })
        .await;
        let url = origin.url("/refused.ppm");
        let mut refused = vec![(
            Overload::Bulk,
            instance.classify_url(&url, WorkClass::Bulk).await,
        )];
        for submission in Self::one_of_each_judge("refused") {
            refused.push((Overload::Judge, instance.judge(submission).await));
        }
        for (expected, refused) in refused {
            assert!(
                matches!(&refused, Err(EngineError::Overloaded { reason, .. }) if *reason == expected),
                "{who}, {expected:?}: {refused:?}"
            );
        }
    }

    async fn unfinished(&self, fleet: &Fleet) -> usize {
        let mut unfinished = 0;
        for id in &self.tasks {
            unfinished += usize::from(!fleet.task(id).await.state.is_terminal());
        }
        unfinished
    }

    /// Lets the tasks go, answers the downloads of the bulk ones, and waits
    /// until all have completed.
    async fn complete(self, fleet: &Fleet, origin: &Origin) {
        self.starts.iter().for_each(Hold::open);
        for _ in 0..self.bulk {
            let download = origin.next("a bulk task downloads its input").await;
            download.reply(Reply::Body(ppm(8, 8, 1)));
        }
        for id in &self.tasks {
            let task = fleet.finished(id).await;
            assert_eq!(task.state, TaskState::Completed, "{task:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_full_of_bulk_work_and_judges_accept_and_run_interactive_work() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let origin = Origin::start();
        let toml = one_of_each();
        let mut instances = Vec::new();
        // One process owns a SQLite file.
        let count = if fleet.store.several_mains() { 2 } else { 1 };
        for who in ["a", "b"].into_iter().take(count) {
            let instance = judging(fleet, who, &toml).await;
            instance.recover().await;
            instances.push(instance);
        }
        let all: Vec<_> = instances.iter().collect();
        let backlog = Backlog::fill(&all, &origin).await;
        for instance in &instances {
            Backlog::assert_full(instance, &origin).await;
            let id = instance.classify(classify_plan(), ppm(8, 8, 1)).await;
            let task = fleet.finished(&id).await;
            assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
            Backlog::assert_full(instance, &origin).await;
        }
        assert_eq!(backlog.unfinished(fleet).await, count + 3, "{backend}");
        backlog.complete(fleet, &origin).await;
        for instance in &instances {
            instance.idle().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_instance_full_of_bulk_work_and_judges_takes_the_interactive_task_a_stop_left() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let toml = one_of_each();
        let a = judging(fleet, "a", &toml).await;
        let b = judging(fleet, "b", &toml).await;
        a.recover().await;
        b.recover().await;
        // Before bulk work waits, whose turn their slots would be.
        let mut stopping = Vec::new();
        for who in ["c", "d"] {
            let c = fleet.start_handle(who, &without_judges()).await;
            let url = origin.url("/left.ppm");
            let left = c.classify_url(&url, WorkClass::Interactive).await.unwrap();
            let download = origin.next(&format!("{who} downloads the input")).await;
            stopping.push((c, left, download));
        }
        let backlog = Backlog::fill(&[&a, &b], &origin).await;

        for ((taker, other), (c, left, _download)) in [(&a, &b), (&b, &a)].into_iter().zip(stopping)
        {
            // The other one's claims of it wait, so only the taker can.
            let id = left.clone();
            let kept_off = other.hold_storage(
                usize::MAX,
                move |call| matches!(call, Call::Claim(task, _) if *task == id),
            );
            c.give_back().await;

            let download = origin.next("the task is taken").await;
            Backlog::assert_full(taker, &origin).await;
            download.reply(Reply::Body(ppm(8, 8, 1)));
            let task = fleet.finished(&left).await;
            assert_eq!(
                (task.state, task.attempts),
                (TaskState::Completed, 0),
                "{task:?}"
            );
            assert_eq!(fleet.log.claims(taker.who, &left), 1, "{}", taker.who);
            kept_off.open();
        }

        assert_eq!(backlog.unfinished(fleet).await, 5);
        backlog.complete(fleet, &origin).await;
        a.idle().await;
        b.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_on_sqlite_full_of_bulk_work_and_judges_runs_all_it_was_left() {
    fleet_test(async |fleet| {
        if fleet.store.several_mains() {
            return;
        }
        let origin = Origin::start();
        let toml = one_of_each();
        let a = judging(fleet, "a", &toml).await;
        let Backlog { bulk, tasks, .. } = Backlog::fill(&[&a], &origin).await;
        let url = origin.url("/left.ppm");
        let left = a.classify_url(&url, WorkClass::Interactive).await.unwrap();
        let _download = origin.next("a downloads the input").await;
        a.crash();

        let b = judging(fleet, "b", &toml).await;
        assert_eq!(b.recover().await, 2, "the two that a ran");
        for _ in 0..=bulk {
            let download = origin.next("b downloads an input").await;
            download.reply(Reply::Body(ppm(8, 8, 1)));
        }
        for id in tasks.iter().chain([&left]) {
            let task = fleet.finished(id).await;
            assert_eq!(task.state, TaskState::Completed, "{task:?}");
        }
        b.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_starts_at_the_next_free_place_before_interactive_work_that_waits_longer() {
    fleet_test(async |fleet| {
        for places in [1, 2] {
            let case = format!("{}, {places} places", fleet.backend);
            let toml = format!("[app]\nmax_concurrent = {places}\n{}", toml());
            let a = judging(fleet, "a", &toml).await;
            a.recover().await;
            // Each run stops at its start, in the order they got their places.
            let started = Arc::new(Mutex::new(Vec::new()));
            let starts = Arc::clone(&started);
            let start = a.hold_storage(usize::MAX, move |call| {
                let mut starts = starts.lock().unwrap();
                match call {
                    Call::TaskInput(id) if !starts.contains(id) => starts.push(id.clone()),
                    _ => return false,
                }
                true
            });
            let mut interactive = Vec::new();
            for n in 0..3 {
                interactive.push(a.classify(classify_plan(), ppm(8, 8, n)).await);
                if usize::from(n) < places {
                    start.entered("one of the first runs has a place").await;
                }
            }
            let request = format!("places-{places}");
            let judged = a.judge(submission(&request, &[])).await.unwrap();
            for n in 3..5 {
                interactive.push(a.classify(classify_plan(), ppm(8, 8, n)).await);
            }

            // Each place that gets free goes to the next run in line.
            for _ in places..6 {
                start.release();
                start.entered("the next run gets the free place").await;
            }
            start.open();
            for id in interactive.iter().chain([&judged]) {
                let task = fleet.finished(id).await;
                assert_eq!(task.state, TaskState::Completed, "{case}: {task:?}");
            }
            a.idle().await;

            let started = started.lock().unwrap().clone();
            assert_eq!(started.len(), 6, "{case}");
            let place = started.iter().position(|id| *id == judged);
            assert_eq!(place, Some(places), "{case}: the judge's turn");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_taken_over_mid_screening_gives_the_judgement_its_first_instance_would_have() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let shared = fleet.store.several_mains();
        let start_b = async || {
            let b = judging_by(fleet, "b", &toml(), &unreached()).await;
            b.recover().await;
            b
        };
        let a = judging(fleet, "a", &toml()).await;
        let image = a.classify(classify_plan(), ppm(8, 8, 1)).await;
        fleet.finished(&image).await;
        a.idle().await;
        let policy = pinned(a.engine());
        let living = if shared { Some(start_b().await) } else { None };

        let second = hold_second_screen(&a);
        let id = a.judge(submission("r", &[&image])).await.unwrap();
        second.entered("a stores its second screen").await;
        a.crash();
        let before = screens(&*fleet.store, &id).await;
        assert_eq!(before.len(), 1, "{backend}");
        let b = match living {
            Some(b) => b,
            None => start_b().await,
        };
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.error, None, "{backend}");
        assert_eq!(task.state, TaskState::Completed, "{backend}");
        assert_eq!(task.attempts, 0, "{backend}: it had stored a screen");
        assert_eq!(fleet.log.claims("b", &id), 1, "{backend}");
        let after = screens(&*fleet.store, &id).await;
        assert_eq!(after.len(), 2, "{backend}");
        assert!(after.contains(&before[0]), "{backend}: the finished screen");
        assert_eq!(screened(b.engine()), 1, "{backend}: texts b screened");
        assert_ne!(policy.revision(), pinned(b.engine()).revision());
        assert_eq!(task.revision, policy.revision(), "{backend}");
        let judged = judgement(&*fleet.store, &id).await;
        assert!(judged == expected(&*fleet.store, &id, &policy, &secret("1")).await);
        let labels = &judged.sets[0].labels;
        assert!(labels.iter().all(|label| label.triggered), "{backend}");
        assert_ended_once(fleet, &id, TaskState::Completed, backend);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_before_the_finish_leaves_no_judgement_and_the_next_instance_stores_it() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let policy = pinned(a.engine());
        let finish = a.hold_storage(1, |call| matches!(call, Call::FinishTask(..)));
        let id = a.judge(submission("r", &[])).await.unwrap();
        finish.entered("a finishes the task").await;
        a.crash();
        let left = fleet.store.judgement(&id).await.unwrap();
        assert!(left.is_none(), "{backend}");
        assert_eq!(fleet.task(&id).await.state, TaskState::Processing);

        let b = judging(fleet, "b", &toml()).await;
        b.recover().await;
        let task = fleet.finished(&id).await;
        b.idle().await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(screened(b.engine()), 0, "{backend}: texts b screened");
        let judged = judgement(&*fleet.store, &id).await;
        assert!(judged == expected(&*fleet.store, &id, &policy, &secret("1")).await);
        assert_ended_once(fleet, &id, TaskState::Completed, backend);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_screen_of_another_model_revision_is_run_again_by_the_instance_that_takes_over() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let policy = pinned(a.engine());
        let id = crash_mid_screening(fleet, a, "r").await;
        let before = screens(&*fleet.store, &id).await;

        // A model's label names are part of its revision.
        let renamed = toml().replace("0 = \"ok\"", "0 = \"fine\"");
        let b = judging(fleet, "b", &renamed).await;
        b.recover().await;
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(screened(b.engine()), 2, "{backend}: texts b screened");
        let after = screens(&*fleet.store, &id).await;
        assert_eq!(after.len(), 2, "{backend}");
        let live = b.engine().live();
        let now = live.workers.mr1("bert").unwrap().to_string();
        assert_ne!(before[0].1.mr1.as_ref(), Some(&now), "{backend}");
        for (_, screen) in &after {
            assert_eq!(screen.mr1.as_ref(), Some(&now), "{backend}");
        }
        let judged = judgement(&*fleet.store, &id).await;
        assert!(judged == expected(&*fleet.store, &id, &policy, &secret("1")).await);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_taken_over_where_a_label_of_its_policy_changed_fails_and_a_new_request_is_judged()
{
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let id = crash_mid_screening(fleet, a, "r").await;

        // The label keeps its name and gets another id.
        let moved = toml().replace("0 = \"ok\", 1 = \"toxic\"", "0 = \"toxic\", 1 = \"ok\"");
        assert_ne!(moved, toml());
        let b = judging(fleet, "b", &moved).await;
        b.recover().await;
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Failed, "{backend}: {task:?}");
        let error = task.error.unwrap();
        assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{backend}");
        let message = &error.message;
        assert!(
            message.contains("labels of model `bert` changed"),
            "{message}"
        );
        assert!(message.contains("new request_id"), "{message}");
        assert!(!message.contains("toxic"), "{message}");
        assert_eq!(screened(b.engine()), 0, "{backend}: texts b screened");
        assert_eq!(fleet.log.claims("b", &id), 1, "{backend}: no retry");
        assert_ended_once(fleet, &id, TaskState::Failed, backend);
        assert!(fleet.store.judgement(&id).await.unwrap().is_none());

        let again = b.judge(submission("r2", &[])).await.unwrap();
        let task = fleet.finished(&again).await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_whose_deadline_passes_in_line_or_mid_screening_fails_and_keeps_its_screens() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let toml = format!("[app]\nmax_concurrent = 1\n{}", toml());
        let a = judging(fleet, "a", &toml).await;
        a.recover().await;

        // Another judge's task has the only place.
        let start = hold_start(&a);
        let [_, posts] = Backlog::one_of_each_judge("first");
        let busy = a.judge(posts).await.unwrap();
        start.entered("the other judge's task has the place").await;
        let in_line = JudgeSubmission {
            deadline_seconds: Some(1),
            ..submission("in line", &[])
        };
        let id = a.judge(in_line).await.unwrap();
        let task = fleet.finished(&id).await;
        assert_expired(&task, &task, &format!("{backend}, in line"));
        assert!(screens(&*fleet.store, &id).await.is_empty(), "{backend}");
        start.release();
        // It leaves the screens' model loaded, so the next first screen takes
        // no time.
        let task = fleet.finished(&busy).await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        a.idle().await;
        assert_ended_once(fleet, &id, TaskState::Failed, backend);

        let second = hold_second_screen(&a);
        let screening = JudgeSubmission {
            deadline_seconds: Some(5),
            ..submission("screening", &[])
        };
        let id = a.judge(screening).await.unwrap();
        second.entered("a stores its second screen").await;
        let task = fleet.finished(&id).await;
        a.idle().await;
        let case = format!("{backend}, screening");
        assert_expired(&task, &task, &case);
        let kept = screens(&*fleet.store, &id).await;
        assert_eq!(kept.len(), 1, "{case}");
        assert_eq!(kept[0].1.state, StepState::Done, "{case}");
        assert!(fleet.store.judgement(&id).await.unwrap().is_none());
        assert_ended_once(fleet, &id, TaskState::Failed, &case);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_overdue_judge_a_crash_left_is_failed_by_any_instance_whatever_it_lacks() {
    scratch_fleet_test(async |fleet, scratch| {
        for lacks in ["nothing", "judge", "model"] {
            let case = format!("{}, lacks {lacks}", fleet.backend);
            let a = judging(fleet, "a", &toml()).await;
            let id = crash_mid_screening(fleet, a, lacks).await;
            let before = screens(&*fleet.store, &id).await;
            scratch.pass_deadline(&id, Duration::from_secs(1)).await;
            let due = fleet.task(&id).await;

            // After the crash it is the only instance, so nobody has what it
            // lacks.
            let b = match lacks {
                "judge" => fleet.start_handle("b", &without_judges()).await,
                "model" => {
                    let (toml, secret) = (toml(), secret("1"));
                    let b = fleet.start_judging("b", &toml, &secret, rename_bert).await;
                    b.takes_judges().await;
                    b
                }
                _ => judging(fleet, "b", &toml()).await,
            };
            b.recover().await;
            let task = fleet.finished(&id).await;
            b.idle().await;

            assert_expired(&task, &due, &case);
            assert_eq!(fleet.log.batches("b", &id), 0, "{case}: screens b stored");
            assert!(screens(&*fleet.store, &id).await == before, "{case}");
            assert!(fleet.store.judgement(&id).await.unwrap().is_none());
            assert_ended_once(fleet, &id, TaskState::Failed, &case);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_judge_a_crash_left_ends_cancelled_on_an_instance_without_the_judge() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let id = crash_mid_screening(fleet, a, "r").await;
        let b = fleet.start_handle("b", &without_judges()).await;
        b.cancel(&id).await;
        assert_eq!(fleet.task(&id).await.state, TaskState::Processing);
        b.recover().await;
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Cancelled, "{backend}: {task:?}");
        assert_eq!(task.error, None, "{backend}");
        assert!(fleet.store.judgement(&id).await.unwrap().is_none());
        assert_ended_once(fleet, &id, TaskState::Cancelled, backend);
    })
    .await;
}

/// Which of a cancel through another instance and the deadline's failure is
/// stored first, the other one being held in its own write.
#[derive(Debug, Clone, Copy, PartialEq)]
enum First {
    Cancel,
    Expiry,
    /// Both writes go at once.
    Neither,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_a_cancel_and_an_expiry_in_the_same_moment_the_first_one_stored_wins() {
    fleet_test(async |fleet| {
        // The default lease: a doesn't learn of the cancel by a renewal.
        let a = judging(fleet, "a", JUDGES).await;
        let b = fleet.start_handle("b", CLASSIFY).await;
        for first in [First::Cancel, First::Expiry, First::Neither] {
            let case = format!("{}, first: {first:?}", fleet.backend);
            let screen = a.hold_storage(1, |call| matches!(call, Call::WriteBatch(..)));
            let expiry = a.hold_storage(1, |call| {
                matches!(call, Call::FinishTask(_, TaskState::Failed, _))
            });
            let request = b.hold_storage(1, |call| matches!(call, Call::RequestCancel(..)));
            let submission = JudgeSubmission {
                deadline_seconds: Some(1),
                ..submission(&format!("{first:?}"), &[])
            };
            let id = a.judge(submission).await.unwrap();
            let cancel = b.spawn_cancel(&id);
            request.entered("b stores the cancel").await;
            expiry.entered("a stores the deadline's failure").await;
            match first {
                First::Cancel => {
                    request.release();
                    joined(cancel).await;
                    expiry.release();
                }
                First::Expiry => {
                    expiry.release();
                    fleet.finished(&id).await;
                    request.release();
                    joined(cancel).await;
                }
                First::Neither => {
                    request.release();
                    expiry.release();
                    joined(cancel).await;
                }
            }
            let task = fleet.finished(&id).await;
            // The screen's write may never have been reached.
            screen.open();
            a.idle().await;
            b.idle().await;

            let cancelled = fleet
                .log
                .count(|who, call| who == "b" && *call == Call::RequestCancel(id.clone(), true))
                == 1;
            match first {
                First::Cancel => assert!(cancelled, "{case}"),
                First::Expiry => assert!(!cancelled, "{case}"),
                First::Neither => {}
            }
            if cancelled {
                assert_eq!(task.state, TaskState::Cancelled, "{case}: {task:?}");
                assert_eq!(task.error, None, "{case}");
            } else {
                assert_expired(&task, &task, &case);
            }
            assert_eq!(fleet.task(&id).await, task, "{case}: it stays so");
            assert!(fleet.store.judgement(&id).await.unwrap().is_none());
            assert_ended_once(fleet, &id, task.state, &case);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_of_a_removed_judge_fails_by_name_at_once_on_sqlite_and_waits_for_a_main_elsewhere()
{
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let id = crash_mid_screening(fleet, a, "r").await;
        let b = fleet.start_handle("b", &without_judges()).await;
        b.recover().await;
        if fleet.store.several_mains() {
            wait_until("the crashed claim is freed", async || {
                fleet.task(&id).await.state == TaskState::Queued
            })
            .await;
            // Until b was in touch for long enough to know that no other main
            // has the judge. A fixed wait, for something that must not happen.
            tokio::time::sleep(3 * LEASE).await;
            let task = fleet.task(&id).await;
            assert_eq!(task.state, TaskState::Queued, "{backend}: {task:?}");
            b.idle().await;
            return;
        }
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Failed, "{backend}: {task:?}");
        let error = task.error.unwrap();
        assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{backend}");
        assert_eq!(
            error.message,
            "judge `profiles` is not configured on any instance sharing the database"
        );
        assert_ended_once(fleet, &id, TaskState::Failed, backend);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judges_task_a_crash_left_waits_for_the_full_instance_that_has_its_judge() {
    shared_fleet_test(async |fleet| {
        let b = fleet.start_handle("b", &without_judges()).await;
        b.recover().await;
        let c = judging(fleet, "c", &one_of_each()).await;
        c.recover().await;
        let start = hold_start(&c);
        let [_, own] = Backlog::one_of_each_judge("own");
        let own = c.judge(own).await.unwrap();
        start.entered("c's own judge task has its place").await;

        let a = judging(fleet, "a", &toml()).await;
        let id = crash_mid_screening(fleet, a, "left").await;
        wait_until("the crashed claim is freed", async || {
            fleet.task(&id).await.state == TaskState::Queued
        })
        .await;
        // A fixed wait, for something that must not happen.
        tokio::time::sleep(2 * LEASE).await;
        let left = fleet.task(&id).await;
        assert_eq!(left.state, TaskState::Queued, "{left:?}");
        assert_eq!(fleet.log.claims("c", &id), 0, "c is full");

        start.release();
        assert_eq!(fleet.finished(&own).await.state, TaskState::Completed);
        let task = fleet.finished(&id).await;
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
        assert_eq!(fleet.log.claims("b", &id), 0);
        b.idle().await;
        c.idle().await;
        assert_ended_once(fleet, &id, TaskState::Completed, "surrealdb");
    })
    .await;
}

/// Where a judge's run stands when one of its sources is deleted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Reached {
    Screening,
    /// Its screens are stored, and the copies not read yet.
    Copies,
    /// It has read the copies, and judged them.
    Finish,
    /// The same, and its finish and the delete are written at once.
    Racing,
}

impl Reached {
    pub(super) const ALL: [Self; 4] = [Self::Screening, Self::Copies, Self::Finish, Self::Racing];

    /// Holds `instance`'s next judge run once it stands here.
    pub(super) fn hold(self, instance: &Instance<Engine>) -> Hold {
        instance.hold_storage(1, move |call| match self {
            Self::Screening => matches!(call, Call::WriteBatch(..)),
            Self::Copies => matches!(call, Call::TaskRefs(_)),
            Self::Finish | Self::Racing => {
                matches!(call, Call::FinishTask(_, TaskState::Completed, _))
            }
        })
    }

    /// The judge task `id`, which `judge` ran under [`POLICY`] or
    /// [`partial`], ended without its only source, `s0`, which was deleted
    /// while the run stood here.
    pub(super) async fn assert_judged_without_source(
        self, fleet: &Fleet, judge: &Instance<Engine>, id: &str, case: &str,
    ) {
        let policy = pinned(judge.engine());
        let task = fleet.task(id).await;
        let refs = fleet.store.task_refs(id).await.unwrap();
        assert_eq!(refs.len(), 1, "{case}");
        assert!(refs[0].copy.is_none(), "{case}");
        let completions = |written| {
            let finish = Call::FinishTask(id.to_string(), TaskState::Completed, written);
            fleet.log.count(|_, call| *call == finish)
        };
        assert_ended_once(fleet, id, task.state, case);
        let stored = fleet.store.judgement(id).await.unwrap();
        if self == Self::Racing && completions(false) == 0 {
            // The finish landed first, while the copy was there.
            assert_eq!(completions(true), 1, "{case}");
            assert_eq!(unread(&stored.unwrap()), [], "{case}");
            return;
        }
        let refused = matches!(self, Self::Finish | Self::Racing);
        assert_eq!(completions(false), usize::from(refused), "{case}");
        if policy.on_missing == OnMissing::Fail {
            assert_failed_without_source(&task, case);
            assert!(stored.is_none(), "{case}");
        } else {
            assert_eq!(task.state, TaskState::Completed, "{case}: {task:?}");
            let judged = stored.unwrap();
            assert_eq!(unread(&judged), [(unit("s0"), ReadState::Missing)]);
            assert!(judged.low_coverage, "{case}");
            let nudity = &judged.sets[0].labels[0];
            assert!(!nudity.triggered, "{case}: the copy was used");
            let expected = expected(&*fleet.store, id, &policy, &secret("1")).await;
            assert!(judged == expected, "{case}");
        }
    }
}

/// `task`, whose policy takes no missing result, failed for its deleted source
/// `s0`.
pub(super) fn assert_failed_without_source(task: &Task, case: &str) {
    assert_eq!(task.state, TaskState::Failed, "{case}");
    assert_eq!(
        task.error.as_ref().unwrap().message,
        "parts[1] (`s0`): its source was deleted; 1 result of 1 part can't be used",
        "{case}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_deleted_through_another_instance_while_its_judge_runs_is_missing() {
    fleet_test(async |fleet| {
        for policy in [POLICY.to_string(), partial()] {
            let a = judging_by(fleet, "a", &toml(), &policy).await;
            let b = fleet.start_handle("b", &without_judges()).await;
            for reached in Reached::ALL {
                let fails = policy == POLICY;
                let case = format!("{}, {reached:?}, fails: {fails}", fleet.backend);
                let source = a.classify(classify_plan(), ppm(8, 8, 1)).await;
                fleet.finished(&source).await;
                a.idle().await;
                let held = reached.hold(&a);
                let submission = submission(&case, &[&source]);
                let id = a.judge(submission).await.unwrap();
                held.entered("a's run gets that far").await;
                if reached == Reached::Racing {
                    let deleting = b.hold_storage(1, |call| matches!(call, Call::DeleteTask(..)));
                    let delete = b.spawn_delete(&source);
                    deleting.entered("b deletes the source").await;
                    held.release();
                    deleting.release();
                    joined(delete).await;
                } else {
                    joined(b.spawn_delete(&source)).await;
                    held.release();
                }
                fleet.finished(&id).await;
                a.idle().await;
                b.idle().await;
                reached
                    .assert_judged_without_source(fleet, &a, &id, &case)
                    .await;
            }
        }
    })
    .await;
}

/// Lets two submissions that both hold their task's create go at once; their
/// answers.
async fn race(
    a: &Instance<Engine>, b: &Instance<Engine>,
    on_a: impl FnOnce() -> tokio::task::JoinHandle<Result<Submitted, EngineError>>,
    on_b: impl FnOnce() -> tokio::task::JoinHandle<Result<Submitted, EngineError>>,
) -> [Result<Submitted, EngineError>; 2] {
    let store_a = a.hold_storage(1, |call| matches!(call, Call::CreateTask(..)));
    let store_b = b.hold_storage(1, |call| matches!(call, Call::CreateTask(..)));
    let (on_a, on_b) = (on_a(), on_b());
    store_a.entered("a stores its task").await;
    store_b.entered("b stores its task").await;
    store_a.release();
    store_b.release();
    [joined(on_a).await, joined(on_b).await]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_request_id_through_two_instances_at_once_makes_one_task_or_a_conflict_naming_its_kind()
{
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let a = judging(fleet, "a", &toml()).await;
        let b = judging(fleet, "b", &toml()).await;

        let same = || submission("same", &[]);
        let judged = race(&a, &b, || a.spawn_judge(same()), || b.spawn_judge(same())).await;
        let [first, second] = judged.map(Result::unwrap);
        assert_eq!(first.id, second.id, "{backend}");
        assert_ne!(first.existing, second.existing, "{backend}");
        assert_eq!(fleet.requested(None, "same").await.len(), 1, "{backend}");
        let task = fleet.finished(&first.id).await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        a.idle().await;
        b.idle().await;
        assert_ended_once(fleet, &first.id, TaskState::Completed, backend);

        for (judge, classify) in [(&a, &b), (&b, &a)] {
            let key = format!("judge on {}", judge.who);
            let answers = race(
                judge,
                classify,
                || judge.spawn_judge(submission(&key, &[])),
                || classify.spawn_request(ppm(8, 8, 1), &key),
            )
            .await;
            let stored = fleet.requested(None, &key).await;
            assert_eq!(stored.len(), 1, "{backend}, {key}: {stored:?}");
            let stored = &stored[0];
            let (won, lost) = match answers {
                [Ok(won), Err(lost)] => {
                    assert_eq!(stored.kind, TaskKind::Judge, "{backend}, {key}");
                    (won, lost)
                }
                [Err(lost), Ok(won)] => {
                    assert_eq!(stored.kind, TaskKind::Classify, "{backend}, {key}");
                    (won, lost)
                }
                other => panic!("{backend}, {key}: {other:?}"),
            };
            assert_eq!((won.id.as_str(), won.existing), (stored.id.as_str(), false));
            assert!(
                matches!(
                    &lost,
                    EngineError::RequestConflict { request_id, kind }
                        if *request_id == key && *kind == stored.kind
                ),
                "{backend}, {key}: {lost:?}"
            );
            let task = fleet.finished(&won.id).await;
            assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
            a.idle().await;
            b.idle().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_secret_lets_a_waiting_judge_run_and_stops_instances_with_the_old_one() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let (old, new) = (secret("1"), secret("2"));
        let a = judging(fleet, "a", &toml()).await;
        // It never looks for tasks, so the one a leaves is b's.
        let c = judging(fleet, "c", &toml()).await;
        let policy = pinned(a.engine());
        let start = hold_start(&a);
        let id = a.judge(submission("r", &[])).await.unwrap();
        start.entered("a starts the task").await;
        a.crash();

        let b = fleet
            .start_judging("b", &toml(), &new, |config| follow(config, POLICY))
            .await;
        b.recover().await;
        let what = format!("the task waits again on {backend}");
        wait_until(what, async || {
            fleet.task(&id).await.state == TaskState::Queued
        })
        .await;
        // Two reads of the accepted id.
        tokio::time::sleep(LEASE * 2).await;
        assert_eq!(fleet.task(&id).await.state, TaskState::Queued, "{backend}");
        assert_eq!(fleet.log.claims("b", &id), 0, "{backend}");
        assert!(screens(&*fleet.store, &id).await.is_empty(), "{backend}");
        let refused = b.judge(submission("too early", &[])).await;
        assert!(
            matches!(refused, Err(EngineError::JudgeUnavailable(_))),
            "{backend}: {refused:?}"
        );

        fleet.store.replace_secret_id(new.id(), "n").await.unwrap();
        let task = fleet.finished(&id).await;
        b.idle().await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        let judged = judgement(&*fleet.store, &id).await;
        assert!(judged.secret_id == *new.id(), "{backend}");
        assert!(judged == expected(&*fleet.store, &id, &policy, &new).await);

        let watch = c.engine().secret_watch().unwrap();
        let what = format!("c learns of the new secret on {backend}");
        wait_until(what, async || watch.problem().is_some()).await;
        let refused = c.judge(submission("old secret", &[])).await;
        let Err(EngineError::JudgeUnavailable(reason)) = refused else {
            panic!("{backend}: {refused:?}");
        };
        assert!(reason.contains(old.id().as_str()), "{backend}: {reason}");
        assert!(fleet.requested(None, "old secret").await.is_empty());
        let id = b.judge(submission("new secret", &[])).await.unwrap();
        assert_eq!(fleet.finished(&id).await.state, TaskState::Completed);
        b.idle().await;
        c.idle().await;
    })
    .await;
}
