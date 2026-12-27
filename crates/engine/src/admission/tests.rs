use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::Input;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{RunProfile, Task, TaskKind, WorkClass};
use apollo_storage::dto::{NewJudge, NewTask, TaskInput};
use apollo_storage::store::Storage;
use apollo_storage::testing::SqliteScratch;
use apollo_storage::{Holder, StorageError, TaskLease};

use super::line_counts::{Accepted, JudgeNumbers, LineCounts, NewWork};
use super::{Admission, Reservation};
use crate::error::{EngineError, Overload};
use crate::live::Live;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::store::Scratch;
use crate::testing::{StallGate, Stalled, WAIT, subject_of, wait_within};

/// Two tasks in flight at most, and one per `vit`; `bert` has no limit of
/// its own.
const LIMITS: &str = r#"
    [app]
    max_pending = 2

    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    max_pending = 1
    [models.bert]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
"#;

fn labels(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// The overload reason and message of a refusal.
fn refusal(result: Result<Reservation, EngineError>) -> (Overload, String) {
    match result {
        Err(EngineError::Overloaded { reason, message }) => (reason, message),
        Err(e) => panic!("refused for another reason: {e}"),
        Ok(_) => panic!("admitted"),
    }
}

fn counts(admission: &Admission) -> (usize, usize, usize) {
    let taken = admission.taken();
    let model = |label: &str| taken.models.get(label).copied().unwrap_or(0);
    (taken.in_flight, model("vit"), model("bert"))
}

#[test]
fn a_task_takes_one_place_overall_and_one_per_model_until_its_reservation_drops() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let both = admission
        .admit(
            &tiny.live,
            WorkClass::Interactive,
            &labels(&["vit", "bert"]),
        )
        .unwrap();
    assert_eq!(counts(&admission), (1, 1, 1));
    let bert = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))
        .unwrap();
    assert_eq!(counts(&admission), (2, 1, 2));
    drop(both);
    assert_eq!(counts(&admission), (1, 0, 1));
    drop(bert);
    assert_eq!(counts(&admission), (0, 0, 0));
    assert!(
        admission.taken().models.is_empty(),
        "a model at 0 is not listed"
    );
}

#[test]
fn past_max_pending_a_task_is_refused_as_a_full_queue_and_takes_nothing() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let _first = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))
        .unwrap();
    let _second = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))
        .unwrap();
    assert_eq!(
        refusal(admission.admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))),
        (
            Overload::Queue,
            "queue full (2 items in flight, limit 2)".to_string()
        )
    );
    assert_eq!(counts(&admission), (2, 0, 2));
}

#[test]
fn past_a_model_s_own_max_pending_a_task_is_refused_naming_the_model_and_takes_nothing() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let vit = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["vit"]))
        .unwrap();
    assert_eq!(
        refusal(admission.admit(
            &tiny.live,
            WorkClass::Interactive,
            &labels(&["bert", "vit"])
        )),
        (
            Overload::Model,
            "model 'vit' has 1 inputs in flight, limit 1".to_string()
        )
    );
    assert_eq!(counts(&admission), (1, 1, 0));
    // Another model still has room, and vit has once its task is done.
    let _bert = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))
        .unwrap();
    drop(vit);
    let _vit = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["vit"]))
        .unwrap();
    assert_eq!(counts(&admission), (2, 1, 1));
}

#[test]
fn without_limits_every_task_is_admitted() {
    let mut tiny = TinyLive::new(LIMITS);
    tiny.live.max_pending = 0;
    let admission = Admission::default();
    let held: Vec<_> = (0..5)
        .map(|_| {
            admission
                .admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))
                .unwrap()
        })
        .collect();
    assert_eq!(counts(&admission), (5, 0, 5));
    drop(held);
    assert_eq!(counts(&admission), (0, 0, 0));
}

#[test]
fn a_resumed_task_takes_its_places_whatever_the_limits_say() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let held: Vec<_> = (0..3)
        .map(|_| admission.admit_resumed(WorkClass::Interactive, &labels(&["vit"])))
        .collect();
    assert_eq!(counts(&admission), (3, 3, 0));
    assert_eq!(
        refusal(admission.admit(&tiny.live, WorkClass::Interactive, &labels(&["bert"]))).0,
        Overload::Queue
    );
    drop(held);
    assert_eq!(counts(&admission), (0, 0, 0));
}

#[test]
fn a_held_reservation_is_given_back_once_when_its_task_is_released() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let reservation = admission
        .admit(&tiny.live, WorkClass::Interactive, &labels(&["vit"]))
        .unwrap();
    admission.hold("t1", reservation);
    assert_eq!(counts(&admission), (1, 1, 0));
    // A clone shares the counters and the held reservations.
    let other = admission.clone();
    assert_eq!(counts(&other), (1, 1, 0));
    assert!(!other.release("t2"), "t2 holds nothing");
    assert!(other.release("t1"));
    assert_eq!(counts(&admission), (0, 0, 0));
    assert!(!admission.release("t1"), "released once");
    assert_eq!(counts(&admission), (0, 0, 0));
}

#[test]
fn concurrent_admissions_never_take_more_than_the_last_place() {
    let tiny = TinyLive::new(LIMITS);
    let live = &tiny.live;
    let admission = Admission::default();
    let admitted: Vec<_> = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..8)
            .map(|_| {
                let admission = admission.clone();
                scope.spawn(move || {
                    admission
                        .admit(live, WorkClass::Interactive, &labels(&["vit"]))
                        .ok()
                })
            })
            .collect();
        tries
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .collect()
    });
    assert_eq!(admitted.len(), 1, "vit has one place");
    assert_eq!(counts(&admission), (1, 1, 0));
}

/// The tiny snapshot of [`LIMITS`] with room for `max_pending_bulk` bulk
/// tasks.
fn with_bulk_limit(max_pending_bulk: usize) -> TinyLive {
    let mut tiny = TinyLive::new(LIMITS);
    tiny.live.max_pending_bulk = max_pending_bulk;
    tiny
}

#[test]
fn past_the_bulk_limit_only_bulk_work_is_refused_until_a_place_is_given_back() {
    let tiny = with_bulk_limit(1);
    let admission = Admission::default();
    let vit = labels(&["vit"]);
    let bulk = admission.admit(&tiny.live, WorkClass::Bulk, &vit).unwrap();
    assert_eq!(
        refusal(admission.admit(&tiny.live, WorkClass::Bulk, &vit)),
        (
            Overload::Bulk,
            "bulk queue full (1 bulk tasks in flight, limit 1)".to_string()
        )
    );
    assert_eq!(admission.taken().bulk, 1, "a refusal takes nothing");
    // The bulk task holds no place of vit, which has one.
    let _interactive = admission
        .admit(&tiny.live, WorkClass::Interactive, &vit)
        .unwrap();
    assert_eq!(counts(&admission), (1, 1, 0));
    drop(bulk);
    assert_eq!(counts(&admission), (1, 1, 0));
    assert_eq!(admission.taken().bulk, 0);
    admission.admit(&tiny.live, WorkClass::Bulk, &vit).unwrap();
}

#[test]
fn full_interactive_limits_refuse_no_bulk_work() {
    let tiny = with_bulk_limit(2);
    let admission = Admission::default();
    let vit = labels(&["vit"]);
    let bert = labels(&["bert"]);
    let _vit = admission
        .admit(&tiny.live, WorkClass::Interactive, &vit)
        .unwrap();
    assert_eq!(
        refusal(admission.admit(&tiny.live, WorkClass::Interactive, &vit)).0,
        Overload::Model
    );
    let _at_the_model_limit = admission.admit(&tiny.live, WorkClass::Bulk, &vit).unwrap();
    let _bert = admission
        .admit(&tiny.live, WorkClass::Interactive, &bert)
        .unwrap();
    assert_eq!(
        refusal(admission.admit(&tiny.live, WorkClass::Interactive, &bert)).0,
        Overload::Queue
    );
    let _at_the_overall_limit = admission.admit(&tiny.live, WorkClass::Bulk, &bert).unwrap();
    assert_eq!(counts(&admission), (2, 1, 1));
    assert_eq!(admission.taken().bulk, 2);
}

#[test]
fn without_a_bulk_limit_every_bulk_task_is_admitted() {
    let tiny = with_bulk_limit(0);
    let admission = Admission::default();
    let held: Vec<_> = (0..5)
        .map(|_| {
            admission
                .admit(&tiny.live, WorkClass::Bulk, &labels(&["vit"]))
                .unwrap()
        })
        .collect();
    assert_eq!(admission.taken().bulk, 5);
    drop(held);
    assert_eq!(admission.taken().bulk, 0);
}

#[test]
fn a_resumed_bulk_task_takes_a_bulk_place_past_the_limit_and_gives_it_back_once() {
    let tiny = with_bulk_limit(1);
    let admission = Admission::default();
    let vit = labels(&["vit"]);
    let _first = admission.admit(&tiny.live, WorkClass::Bulk, &vit).unwrap();
    admission.hold("t1", admission.admit_resumed(WorkClass::Bulk, &vit));
    assert_eq!(admission.taken().bulk, 2);
    assert_eq!(counts(&admission), (0, 0, 0));
    assert!(admission.release("t1"));
    assert!(!admission.release("t1"), "released once");
    assert_eq!(admission.taken().bulk, 1);
    assert_eq!(
        refusal(admission.admit(&tiny.live, WorkClass::Bulk, &vit)).0,
        Overload::Bulk
    );
}

#[test]
fn over_max_memory_both_classes_are_refused() {
    let mut tiny = with_bulk_limit(1);
    tiny.live.max_memory_bytes = Some(1);
    let admission = Admission::default();
    for class in [WorkClass::Interactive, WorkClass::Bulk] {
        let refused = refusal(admission.admit(&tiny.live, class, &labels(&["vit"])));
        assert_eq!(refused.0, Overload::Memory, "{class:?}");
    }
    assert_eq!(counts(&admission), (0, 0, 0));
    assert_eq!(admission.taken().bulk, 0);
}

#[test]
fn concurrent_admissions_of_both_classes_pass_neither_limit() {
    let tiny = with_bulk_limit(3);
    let live = &tiny.live;
    let admission = Admission::default();
    let admitted: Vec<_> = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..16)
            .map(|i| {
                let admission = admission.clone();
                let class = if i % 2 == 0 {
                    WorkClass::Interactive
                } else {
                    WorkClass::Bulk
                };
                scope.spawn(move || admission.admit(live, class, &labels(&["bert"])).ok())
            })
            .collect();
        tries
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .collect()
    });
    assert_eq!(admitted.len(), 5);
    assert_eq!(counts(&admission), (2, 0, 2));
    assert_eq!(admission.taken().bulk, 3);
    drop(admitted);
    assert_eq!(counts(&admission), (0, 0, 0));
    assert_eq!(admission.taken().bulk, 0);
}

/// [`LIMITS`] with the judges `profiles`, which may have two unfinished tasks,
/// and `other`, which may have one, and room for one bulk Classify.
fn with_judges() -> TinyLive {
    let judges = "[judges.profiles]\npolicy = \"p.toml\"\nmax_queued = 2\n\
                  [judges.other]\npolicy = \"o.toml\"\nmax_queued = 1\n";
    let mut tiny = TinyLive::new(&format!("{LIMITS}\n{judges}"));
    tiny.live.max_pending_bulk = 1;
    tiny
}

fn judge(name: &str) -> JudgeName {
    name.parse().unwrap()
}

/// A new task of the judge `name`.
fn admit_judge(
    admission: &Admission, tiny: &TinyLive, name: &str,
) -> Result<Reservation, EngineError> {
    let name = judge(name);
    let configured = tiny.live.judges.get(&name).unwrap();
    admission.admit_judge(&tiny.live, &name, &configured)
}

/// The unfinished tasks of `profiles` and `other`.
fn judged(admission: &Admission) -> (usize, usize) {
    let taken = admission.taken();
    let of = |name: &str| taken.of_judge(&judge(name)).held;
    (of("profiles"), of("other"))
}

#[test]
fn past_a_judges_max_queued_only_its_own_tasks_are_refused_until_a_place_is_given_back() {
    let tiny = with_judges();
    let admission = Admission::default();
    let first = admit_judge(&admission, &tiny, "profiles").unwrap();
    let _second = admit_judge(&admission, &tiny, "profiles").unwrap();
    assert_eq!(
        refusal(admit_judge(&admission, &tiny, "profiles")),
        (
            Overload::Judge,
            "judge `profiles` is full (2 tasks unfinished, limit 2)".to_string()
        )
    );
    assert_eq!(judged(&admission), (2, 0), "a refusal takes nothing");
    assert_eq!(counts(&admission), (0, 0, 0));
    assert_eq!(admission.taken().bulk, 0);

    let vit = labels(&["vit"]);
    let _interactive = admission
        .admit(&tiny.live, WorkClass::Interactive, &vit)
        .unwrap();
    let _bulk = admission.admit(&tiny.live, WorkClass::Bulk, &vit).unwrap();
    let other = admit_judge(&admission, &tiny, "other").unwrap();
    assert_eq!(judged(&admission), (2, 1));
    assert_eq!(
        refusal(admit_judge(&admission, &tiny, "other")).1,
        "judge `other` is full (1 tasks unfinished, limit 1)"
    );

    drop(other);
    assert_eq!(judged(&admission), (2, 0));
    drop(first);
    assert_eq!(judged(&admission), (1, 0));
    let _third = admit_judge(&admission, &tiny, "profiles").unwrap();
    assert_eq!(counts(&admission), (1, 1, 0));
    assert_eq!(admission.taken().bulk, 1);
}

#[test]
fn full_limits_for_other_work_refuse_no_judge() {
    let tiny = with_judges();
    let admission = Admission::default();
    let bert = labels(&["bert"]);
    let _interactive = [(); 2].map(|()| {
        admission
            .admit(&tiny.live, WorkClass::Interactive, &bert)
            .unwrap()
    });
    let _bulk = admission.admit(&tiny.live, WorkClass::Bulk, &bert).unwrap();
    for (class, reason) in [
        (WorkClass::Interactive, Overload::Queue),
        (WorkClass::Bulk, Overload::Bulk),
    ] {
        let refused = refusal(admission.admit(&tiny.live, class, &bert));
        assert_eq!(refused.0, reason);
    }
    let _judge = admit_judge(&admission, &tiny, "profiles").unwrap();
    assert_eq!(judged(&admission), (1, 0));
    assert_eq!(counts(&admission), (2, 0, 2));
    assert_eq!(admission.taken().bulk, 1);
}

#[test]
fn a_resumed_judge_task_passes_a_full_limit_and_new_ones_wait_until_it_is_below() {
    let tiny = with_judges();
    let admission = Admission::default();
    let name = judge("profiles");
    let _new = admit_judge(&admission, &tiny, "profiles").unwrap();
    for id in ["t1", "t2"] {
        admission.hold(id, admission.admit_resumed_judge(&name));
    }
    assert_eq!(
        refusal(admit_judge(&admission, &tiny, "profiles")).1,
        "judge `profiles` is full (3 tasks unfinished, limit 2)"
    );
    assert!(admission.release("t1"));
    assert!(!admission.release("t1"), "released once");
    assert_eq!(judged(&admission), (2, 0));
    assert_eq!(
        refusal(admit_judge(&admission, &tiny, "profiles")).0,
        Overload::Judge
    );
    assert!(admission.release("t2"));
    admit_judge(&admission, &tiny, "profiles").unwrap();
}

#[test]
fn a_judge_without_tasks_is_not_listed() {
    let admission = Admission::default();
    let gone = admission.admit_resumed_judge(&judge("gone"));
    assert_eq!(admission.taken().of_judge(&judge("gone")).held, 1);
    drop(gone);
    assert!(admission.taken().judges.is_empty());
}

#[test]
fn over_max_memory_a_judge_is_refused() {
    let mut tiny = with_judges();
    tiny.live.max_memory_bytes = Some(1);
    let admission = Admission::default();
    let refused = refusal(admit_judge(&admission, &tiny, "profiles"));
    assert_eq!(refused.0, Overload::Memory);
    assert!(admission.taken().judges.is_empty());
}

#[test]
fn concurrent_admissions_never_take_more_than_a_judges_last_place() {
    let tiny = with_judges();
    let admission = Admission::default();
    let _first = admit_judge(&admission, &tiny, "profiles").unwrap();
    let start = std::sync::Barrier::new(8);
    let admitted: Vec<_> = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    admit_judge(&admission, &tiny, "profiles").ok()
                })
            })
            .collect();
        tries
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .collect()
    });
    assert_eq!(admitted.len(), 1);
    assert_eq!(judged(&admission), (2, 0));
}

/// The queued and running tasks of `profiles`, which together are all it holds.
fn queued_and_running(admission: &Admission) -> (usize, usize) {
    let places = admission.taken().of_judge(&judge("profiles"));
    assert_eq!(places.queued() + places.running, places.held);
    (places.queued(), places.running)
}

#[test]
fn a_judge_task_counts_as_running_while_it_is_marked_and_as_queued_otherwise() {
    let admission = Admission::default();
    for id in ["t1", "t2"] {
        admission.hold(id, admission.admit_resumed_judge(&judge("profiles")));
    }
    assert_eq!(queued_and_running(&admission), (2, 0));
    let first = admission.start_running("t1").unwrap();
    assert_eq!(queued_and_running(&admission), (1, 1));
    assert!(admission.start_running("t1").is_none(), "marked already");
    assert_eq!(queued_and_running(&admission), (1, 1));
    let second = admission.start_running("t2").unwrap();
    assert_eq!(queued_and_running(&admission), (0, 2));

    // Dropped before its place is given back, and marked again.
    drop(first);
    assert_eq!(queued_and_running(&admission), (1, 1));
    let first = admission.start_running("t1").unwrap();
    assert_eq!(queued_and_running(&admission), (0, 2));

    // The place first: it gives both counts back, and the mark nothing more.
    assert!(admission.release("t2"));
    assert_eq!(queued_and_running(&admission), (0, 1));
    drop(second);
    assert_eq!(queued_and_running(&admission), (0, 1));

    // A mark left over from an earlier place doesn't touch the next one.
    assert!(admission.release("t1"));
    assert!(admission.taken().judges.is_empty());
    admission.hold("t1", admission.admit_resumed_judge(&judge("profiles")));
    let again = admission.start_running("t1").unwrap();
    drop(first);
    assert_eq!(queued_and_running(&admission), (0, 1));
    drop(again);
    assert_eq!(queued_and_running(&admission), (1, 0));
}

#[test]
fn only_a_held_judge_task_can_be_marked_as_running() {
    let admission = Admission::default();
    for class in [WorkClass::Interactive, WorkClass::Bulk] {
        admission.hold(class.as_str(), admission.admit_resumed(class, &[]));
        assert!(admission.start_running(class.as_str()).is_none());
    }
    assert!(admission.start_running("unknown").is_none());
    assert!(admission.taken().judges.is_empty());
}

#[test]
fn marks_and_places_given_back_at_the_same_moment_leave_no_count() {
    let admission = Admission::default();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let runs: Vec<_> = (0..4)
            .map(|run| {
                let admission = &admission;
                scope.spawn(move || {
                    let id = format!("t{run}");
                    for round in 0..500 {
                        admission.hold(&id, admission.admit_resumed_judge(&judge("profiles")));
                        let mark = admission.start_running(&id).unwrap();
                        if round % 2 == 0 {
                            drop(mark);
                            admission.release(&id);
                        } else {
                            std::thread::scope(|both| {
                                both.spawn(|| admission.release(&id));
                                drop(mark);
                            });
                        }
                    }
                })
            })
            .collect();
        scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let (queued, running) = queued_and_running(&admission);
                assert!(queued + running <= 4);
            }
        });
        let ended: Vec<_> = runs
            .into_iter()
            .map(std::thread::ScopedJoinHandle::join)
            .collect();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(ended.iter().all(Result::is_ok));
    });
    assert!(admission.taken().judges.is_empty());
}

const INTERACTIVE: NewWork = NewWork::Classify {
    class: WorkClass::Interactive,
    at_once: false,
};
const BULK: NewWork = NewWork::Classify {
    class: WorkClass::Bulk,
    at_once: false,
};

fn judged_by(name: &str) -> NewWork {
    NewWork::Judge(judge(name))
}

/// A main's counts over a database, under limits a test can change.
struct Counting {
    counts: Arc<LineCounts>,
    live: Arc<RwLock<Arc<Live>>>,
    folders: TinyFolders,
}

impl Counting {
    /// The main `node` on `store`, with room for two interactive tasks, one
    /// bulk one, two of `profiles` and one of `other`.
    fn new(store: Arc<dyn Storage>, node: &str) -> Self {
        Self::with(store, node, |_| {})
    }

    fn with(store: Arc<dyn Storage>, node: &str, change: impl FnOnce(&mut Live)) -> Self {
        let mut tiny = with_judges();
        change(&mut tiny.live);
        let (live, folders) = tiny.into_shared();
        let live = Arc::new(RwLock::new(live));
        Self {
            counts: Arc::new(LineCounts::new(store, Arc::clone(&live), node)),
            live,
            folders,
        }
    }

    /// Puts its config after `change` in force, as a reload does.
    fn reload(&self, change: impl FnOnce(&mut Config)) {
        let previous = Arc::clone(&self.live.read().unwrap());
        let next = TinyLive::reloaded(&previous, self.folders.dir(), change);
        *self.live.write().unwrap() = Arc::new(next.unwrap());
    }

    /// Puts `limit` in force for interactive tasks and those of `profiles`.
    fn limit_to(&self, limit: u32) {
        self.reload(|config| {
            config.app.max_pending = limit;
            config.judges.get_mut("profiles").unwrap().max_queued = limit;
        });
    }

    async fn refused(&self, work: NewWork) -> (Overload, String) {
        match self.counts.accept(work).await {
            Err(EngineError::Overloaded { reason, message }) => (reason, message),
            Err(e) => panic!("refused for another reason: {e}"),
            Ok(_) => panic!("accepted"),
        }
    }

    async fn accepted(&self, work: NewWork) -> Accepted {
        self.counts.accept(work).await.unwrap()
    }

    /// The interactive, bulk and unfinished `profiles` tasks counted now.
    fn numbers(&self) -> (usize, usize, usize) {
        let numbers = self.counts.numbers().expect("counted");
        let profiles = numbers.judges[&judge("profiles")];
        (numbers.interactive, numbers.bulk, profiles.unfinished)
    }
}

/// Stores the task `id` at `place`, held by a main or not.
async fn store_at(store: &dyn Storage, id: &str, work: &NewWork, place: &str, held: bool) {
    let holder = Holder::Main {
        name: "node-z".into(),
        process: "p1".into(),
    };
    let lease = TaskLease {
        token: id,
        holder: &holder,
        ttl: Duration::from_secs(600),
    };
    let new = NewTask {
        place: place.parse().unwrap(),
        run_on: None,
        max_wait: Duration::from_secs(3600),
        head_start: Duration::ZERO,
        pin: None,
    };
    let (task, input, judged) = match work {
        NewWork::Classify { class, .. } => {
            let mut task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
            task.class = *class;
            (task, TaskInput::new(Input::Text("text".into())), None)
        }
        NewWork::Judge(name) => {
            let mut task = Task::new(id, TaskKind::Judge, "rev", RunProfile::Normal, None);
            task.class = WorkClass::Bulk;
            task.judge = Some(name.clone());
            let secret = SubjectSecret::for_try();
            let judged = NewJudge {
                subject_key_hash: secret.subject_key_hash("user-1"),
                secret_id: secret.id().clone(),
                deadline: Duration::from_secs(3600),
                refs: Vec::new(),
            };
            (task, TaskInput::new(subject_of(&[])), Some(judged))
        }
    };
    store
        .store_task(&task, &input, judged.as_ref(), &new, held.then_some(&lease))
        .await
        .unwrap();
}

/// [`store_at`] where a main puts it: a judge's task at `main`, a Classify at
/// `any`.
async fn store_new(store: &dyn Storage, id: &str, work: &NewWork, held: bool) {
    let place = match work {
        NewWork::Classify { .. } => "any",
        NewWork::Judge(_) => "main",
    };
    store_at(store, id, work, place, held).await;
}

fn stalled(scratch: &Scratch) -> (Arc<dyn Storage>, StallGate) {
    let (store, gate) = Stalled::new(scratch.store());
    (Arc::new(store), gate)
}

/// How often the line was counted.
fn questions(gate: &StallGate) -> usize {
    let lines = gate.lines();
    lines
        .iter()
        .filter(|line| *line == "waiting_counts")
        .count()
}

#[tokio::test]
async fn a_full_line_refuses_new_work_of_its_class_only() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let main = Counting::new(scratch.store(), "node-a");
        // Neither a helper's line nor a judge's task takes a place of a class.
        for i in 0..3 {
            store_at(
                store.as_ref(),
                &format!("gpu-{i}"),
                &INTERACTIVE,
                "only:gpu",
                false,
            )
            .await;
            store_at(
                store.as_ref(),
                &format!("gpu-b{i}"),
                &BULK,
                "only:gpu",
                false,
            )
            .await;
        }
        store_new(store.as_ref(), "j1", &judged_by("profiles"), false).await;
        store_at(store.as_ref(), "i1", &INTERACTIVE, "prefer:gpu", false).await;
        main.counts.refresh().await.unwrap();
        assert_eq!(main.numbers(), (1, 0, 1), "{}", scratch.name());
        drop(main.accepted(INTERACTIVE).await);

        store_at(store.as_ref(), "i2", &INTERACTIVE, "only:node-a", false).await;
        main.counts.refresh().await.unwrap();
        assert_eq!(
            main.refused(INTERACTIVE).await,
            (
                Overload::Queue,
                "queue full (2 items in flight, limit 2)".to_string()
            )
        );
        drop(main.accepted(BULK).await);
        drop(main.accepted(judged_by("profiles")).await);

        store_at(store.as_ref(), "b1", &BULK, "main", false).await;
        store_new(store.as_ref(), "j2", &judged_by("profiles"), false).await;
        main.counts.refresh().await.unwrap();
        assert_eq!(
            main.refused(BULK).await,
            (
                Overload::Bulk,
                "bulk queue full (1 bulk tasks in flight, limit 1)".to_string()
            )
        );
        assert_eq!(
            main.refused(judged_by("profiles")).await,
            (
                Overload::Judge,
                "judge `profiles` is full (2 tasks unfinished, limit 2)".to_string()
            )
        );
        drop(main.accepted(judged_by("other")).await);
        assert_eq!(main.numbers(), (2, 1, 2), "a refusal takes nothing");

        // Another main's own line isn't this one's.
        let other = Counting::new(scratch.store(), "node-b");
        drop(other.accepted(INTERACTIVE).await);

        let unlimited = Counting::with(scratch.store(), "node-a", |live| {
            live.max_pending = 0;
            live.max_pending_bulk = 0;
        });
        for work in [INTERACTIVE, BULK] {
            for _ in 0..5 {
                unlimited.accepted(work.clone()).await.stored(true);
            }
        }
        assert_eq!(unlimited.numbers(), (7, 6, 2));
    })
    .await;
}

#[tokio::test]
async fn a_judge_that_isnt_configured_is_refused_by_name() {
    let scratch = Scratch::sqlite().await;
    let main = Counting::new(scratch.store(), "node-a");
    for _ in 0..2 {
        let refused = main.counts.accept(judged_by("gone")).await.err().unwrap();
        assert_eq!(refused.to_string(), "judge `gone` is not configured");
        main.counts.refresh().await.unwrap();
    }
}

#[tokio::test]
async fn running_work_doesnt_count_toward_max_pending_but_toward_max_queued() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let main = Counting::new(scratch.store(), "node-a");
        for i in 0..3 {
            store_new(store.as_ref(), &format!("i{i}"), &INTERACTIVE, true).await;
            store_new(store.as_ref(), &format!("b{i}"), &BULK, true).await;
        }
        store_new(store.as_ref(), "j1", &judged_by("profiles"), true).await;
        store_new(store.as_ref(), "j2", &judged_by("profiles"), false).await;
        main.counts.refresh().await.unwrap();
        assert_eq!(main.numbers(), (0, 0, 2), "{}", scratch.name());
        assert_eq!(
            main.counts.numbers().unwrap().judges[&judge("profiles")],
            JudgeNumbers {
                unfinished: 2,
                waiting: 1
            }
        );
        assert_eq!(main.refused(judged_by("profiles")).await.0, Overload::Judge);

        // The same for what this main accepted since.
        for work in [INTERACTIVE, BULK] {
            for _ in 0..3 {
                main.accepted(work.clone()).await.stored(false);
            }
        }
        main.accepted(judged_by("other")).await.stored(false);
        assert_eq!(main.numbers(), (0, 0, 2), "{}", scratch.name());
        assert_eq!(
            main.counts.numbers().unwrap().judges[&judge("other")],
            JudgeNumbers {
                unfinished: 1,
                waiting: 0
            }
        );
        assert_eq!(main.refused(judged_by("other")).await.0, Overload::Judge);
    })
    .await;
}

#[tokio::test]
async fn work_taken_at_once_passes_a_full_line_and_counts_only_when_it_waits_after_all() {
    let scratch = Scratch::sqlite().await;
    let main = Counting::new(scratch.store(), "node-a");
    main.accepted(BULK).await.stored(true);
    assert_eq!(main.refused(BULK).await.0, Overload::Bulk);
    let at_once = NewWork::Classify {
        class: WorkClass::Bulk,
        at_once: true,
    };
    let taken = main.accepted(at_once.clone()).await;
    let waits = main.accepted(at_once.clone()).await;
    let dropped = main.accepted(at_once).await;
    assert_eq!(main.numbers().1, 1);
    taken.stored(false);
    drop(dropped);
    assert_eq!(main.numbers().1, 1);
    waits.stored(true);
    assert_eq!(main.numbers().1, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_at_once_never_take_more_than_the_last_place() {
    let scratch = Scratch::sqlite().await;
    let main = Counting::new(scratch.store(), "node-a");
    main.accepted(INTERACTIVE).await.stored(true);
    main.accepted(judged_by("profiles")).await.stored(true);
    for (work, reason) in [
        (INTERACTIVE, Overload::Queue),
        (BULK, Overload::Bulk),
        (judged_by("profiles"), Overload::Judge),
    ] {
        let start = Arc::new(tokio::sync::Barrier::new(16));
        let tries: Vec<_> = (0..16)
            .map(|_| {
                let (counts, start) = (Arc::clone(&main.counts), Arc::clone(&start));
                let work = work.clone();
                tokio::spawn(async move {
                    start.wait().await;
                    counts.accept(work).await
                })
            })
            .collect();
        let mut held = Vec::new();
        for attempt in tries {
            match attempt.await.unwrap() {
                Ok(accepted) => held.push(accepted),
                Err(EngineError::Overloaded { reason: of, .. }) => assert_eq!(of, reason),
                Err(e) => panic!("refused for another reason: {e}"),
            }
        }
        assert_eq!(held.len(), 1, "{reason:?}");
    }
}

#[tokio::test]
async fn a_task_stored_while_a_refresh_is_on_its_way_counts_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for (i, work) in [INTERACTIVE, judged_by("profiles")].iter().enumerate() {
            let direct = scratch.store();
            let (store, gate) = stalled(scratch);
            let main = Counting::new(store, "node-a");
            main.limit_to(100);
            // So the only judge asked about is the one watched.
            main.reload(|config| assert!(config.judges.remove("other").is_some()));
            let question = match work {
                NewWork::Classify { .. } => "waiting_counts",
                NewWork::Judge(_) => "unfinished_of",
            };
            let number = || match (work, main.numbers()) {
                (NewWork::Classify { .. }, (interactive, ..)) => interactive,
                (NewWork::Judge(_), (.., profiles)) => profiles,
            };
            let refresh = || {
                let counts = Arc::clone(&main.counts);
                tokio::spawn(async move { counts.refresh().await })
            };
            let case = format!("{question} on {}", scratch.name());

            // Before the question: the answer has it.
            main.counts.refresh().await.unwrap();
            let accepted = main.accepted(work.clone()).await;
            assert_eq!(number(), 1, "{case}: accepted");
            store_new(direct.as_ref(), &format!("before-{i}"), work, false).await;
            accepted.stored(true);
            assert_eq!(number(), 1, "{case}: stored");
            main.counts.refresh().await.unwrap();
            assert_eq!(number(), 1, "{case}: counted");
            direct.delete_task(&format!("before-{i}")).await.unwrap();
            main.counts.refresh().await.unwrap();
            assert_eq!(number(), 0, "{case}: gone");

            // Stored after the database counted, before its answer came.
            let accepted = main.accepted(work.clone()).await;
            gate.shut_after(question, true);
            let refreshing = refresh();
            assert!(wait_within(WAIT, || gate.is_shut()).await, "{case}");
            store_new(direct.as_ref(), &format!("during-{i}"), work, false).await;
            accepted.stored(true);
            gate.open();
            refreshing.await.unwrap().unwrap();
            assert_eq!(number(), 1, "{case}: not in the answer");
            main.counts.refresh().await.unwrap();
            assert_eq!(number(), 1, "{case}: in the next answer");
            direct.delete_task(&format!("during-{i}")).await.unwrap();
            main.counts.refresh().await.unwrap();

            // Stored after the question was sent, and in its answer. Nobody
            // can tell, so it counts twice until the next answer.
            let accepted = main.accepted(work.clone()).await;
            let asked = gate.calls();
            gate.hold_call(question);
            let refreshing = refresh();
            let sent = || gate.lines()[asked..].iter().any(|line| line == question);
            assert!(wait_within(WAIT, sent).await, "{case}");
            store_new(direct.as_ref(), &format!("early-{i}"), work, false).await;
            accepted.stored(true);
            gate.release_call();
            refreshing.await.unwrap().unwrap();
            assert_eq!(number(), 2, "{case}: twice for a second");
            main.counts.refresh().await.unwrap();
            assert_eq!(number(), 1, "{case}: once again");

            // After the answer, and accepted but not stored over one.
            let accepted = main.accepted(work.clone()).await;
            main.counts.refresh().await.unwrap();
            assert_eq!(number(), 2, "{case}: not stored yet");
            store_new(direct.as_ref(), &format!("after-{i}"), work, false).await;
            accepted.stored(true);
            assert_eq!(number(), 2, "{case}: after the answer");
            main.counts.refresh().await.unwrap();
            assert_eq!(number(), 2, "{case}: after the next answer");
        }
    })
    .await;
}

#[tokio::test]
async fn a_place_of_a_request_that_wasnt_stored_is_free_again() {
    let scratch = Scratch::sqlite().await;
    let main = Counting::new(scratch.store(), "node-a");
    for work in [BULK, judged_by("other")] {
        let accepted = main.accepted(work.clone()).await;
        main.refused(work.clone()).await;
        main.counts.refresh().await.unwrap();
        main.refused(work.clone()).await;
        drop(accepted);
        drop(main.accepted(work).await);
    }
    assert_eq!(main.numbers(), (0, 0, 0));
}

#[tokio::test]
async fn two_mains_on_one_database_both_refuse_within_a_second() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let mains = ["node-a", "node-b"].map(|node| Counting::new(scratch.store(), node));
        let loops = mains.each_ref().map(|main| main.counts.spawn());
        for main in &mains {
            let counted = || main.counts.numbers().is_some();
            assert!(wait_within(WAIT, counted).await, "{}", scratch.name());
        }
        // Full by what the first one accepted.
        let work = [INTERACTIVE, INTERACTIVE, BULK, judged_by("other")];
        for (i, work) in work.iter().enumerate() {
            let accepted = mains[0].accepted(work.clone()).await;
            store_new(store.as_ref(), &format!("t{i}"), work, false).await;
            accepted.stored(true);
        }
        let stored = Instant::now();
        for main in &mains {
            let full = || {
                let numbers = main.counts.numbers().unwrap();
                let other = numbers.judges[&judge("other")].unfinished;
                (numbers.interactive, numbers.bulk, other) == (2, 1, 1)
            };
            assert!(wait_within(WAIT, full).await, "{}", scratch.name());
            for (work, reason) in [
                (INTERACTIVE, Overload::Queue),
                (BULK, Overload::Bulk),
                (judged_by("other"), Overload::Judge),
            ] {
                assert_eq!(main.refused(work).await.0, reason, "{}", scratch.name());
            }
        }
        // One second between two questions, and room for a slow machine.
        let took = stored.elapsed();
        assert!(
            took < Duration::from_secs(2),
            "{}: {took:?}",
            scratch.name()
        );
        for task in loops {
            task.abort();
        }
    })
    .await;
}

#[tokio::test]
async fn a_database_that_doesnt_answer_keeps_the_last_numbers_and_starts_no_second_query() {
    let scratch = Scratch::sqlite().await;
    let (store, gate) = stalled(&scratch);
    let main = Counting::new(store, "node-a");
    store_new(scratch.store().as_ref(), "i1", &INTERACTIVE, false).await;
    let counting = main.counts.spawn();
    assert!(wait_within(WAIT, || main.counts.numbers().is_some()).await);

    gate.hold_call("waiting_counts");
    let before = questions(&gate);
    assert!(wait_within(WAIT, || questions(&gate) > before).await);
    store_new(scratch.store().as_ref(), "i2", &INTERACTIVE, false).await;
    tokio::time::sleep(LineCounts::EVERY * 5 / 2).await;
    assert_eq!(questions(&gate), before + 1, "one is on its way");
    assert_eq!(main.numbers(), (1, 0, 0));
    assert!(main.counts.numbers().unwrap().age >= LineCounts::EVERY * 2);
    main.accepted(INTERACTIVE).await.stored(false);
    main.accepted(INTERACTIVE).await.stored(true);
    assert_eq!(main.refused(INTERACTIVE).await.0, Overload::Queue);
    assert_eq!(questions(&gate), before + 1, "a request asks nothing");

    // Once it has answered the questions go on, one a second.
    let late = questions(&gate);
    gate.release_call();
    assert!(wait_within(WAIT, || main.numbers().0 == 2).await);
    tokio::time::sleep(LineCounts::EVERY * 5 / 2).await;
    let asked = questions(&gate) - late;
    assert!((1..=4).contains(&asked), "{asked} in 2.5 seconds");
    counting.abort();
}

/// Lets a call wait a second for the database.
fn a_second(live: &mut Live) {
    let mut config = Config::clone(&live.config);
    config.database.timeout = 1;
    live.config = Arc::new(config);
}

#[tokio::test]
async fn a_failed_count_keeps_the_last_numbers_and_without_any_a_request_gets_its_error() {
    let scratch = Scratch::sqlite().await;
    let (store, gate) = stalled(&scratch);
    let main = Counting::with(store, "node-a", a_second);
    store_new(scratch.store().as_ref(), "b1", &BULK, false).await;
    main.counts.refresh().await.unwrap();
    gate.hold_call("waiting_counts");
    let error = main.counts.refresh().await.unwrap_err();
    assert!(matches!(error, StorageError::Timeout(_)), "{error}");
    assert_eq!(main.numbers(), (0, 1, 0));
    assert_eq!(main.refused(BULK).await.0, Overload::Bulk);
    // Not counted as far as the raised limit: the last numbers have to do.
    main.limit_to(7);
    drop(main.accepted(INTERACTIVE).await);

    let without_tables = SqliteScratch::create_empty().await;
    let main = Counting::new(without_tables.store(), "node-a");
    let refused = main.counts.accept(BULK).await.err().unwrap();
    assert!(
        matches!(refused, EngineError::Storage(StorageError::Db(_))),
        "{refused}"
    );
    assert!(main.counts.numbers().is_none());
}

#[tokio::test]
async fn a_request_before_the_first_answer_waits_for_it_up_to_the_databases_timeout() {
    let scratch = Scratch::sqlite().await;
    let (store, gate) = stalled(&scratch);
    let main = Counting::with(store, "node-a", a_second);
    gate.hold_call("waiting_counts");
    let counts = [(); 2].map(|()| Arc::clone(&main.counts));
    let [first, second] =
        counts.map(|counts| tokio::spawn(async move { counts.accept(INTERACTIVE).await.err() }));
    assert!(wait_within(WAIT, || questions(&gate) == 1).await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(questions(&gate), 1, "both wait for the same count");
    for refused in [first, second] {
        let refused = refused.await.unwrap();
        assert!(
            matches!(
                refused,
                Some(EngineError::Storage(StorageError::Timeout(limit)))
                    if limit == Duration::from_secs(1)
            ),
            "{refused:?}"
        );
    }

    let waiting = Arc::clone(&main.counts);
    let accepted = tokio::spawn(async move { waiting.accept(INTERACTIVE).await });
    gate.release_call();
    accepted.await.unwrap().unwrap().stored(true);
    assert_eq!(main.numbers().0, 1);
}

#[tokio::test]
async fn a_reload_that_lowers_a_limit_counts_at_once() {
    let scratch = Scratch::sqlite().await;
    let (store, gate) = stalled(&scratch);
    let main = Counting::new(store, "node-a");
    let direct = scratch.store();
    store_new(direct.as_ref(), "i1", &INTERACTIVE, false).await;
    store_new(direct.as_ref(), "j1", &judged_by("profiles"), false).await;
    main.counts.refresh().await.unwrap();
    for work in [INTERACTIVE, judged_by("profiles")] {
        drop(main.accepted(work).await);
    }
    main.limit_to(1);
    for (work, message) in [
        (INTERACTIVE, "queue full (1 items in flight, limit 1)"),
        (
            judged_by("profiles"),
            "judge `profiles` is full (1 tasks unfinished, limit 1)",
        ),
    ] {
        assert_eq!(main.refused(work).await.1, message);
    }
    assert_eq!(questions(&gate), 1, "without a new count");
}

#[tokio::test]
async fn a_raised_limit_is_checked_against_a_count_that_goes_as_far() {
    let scratch = Scratch::sqlite().await;
    let main = Counting::new(scratch.store(), "node-a");
    let direct = scratch.store();
    for i in 0..6 {
        store_new(direct.as_ref(), &format!("i{i}"), &INTERACTIVE, false).await;
        store_new(
            direct.as_ref(),
            &format!("j{i}"),
            &judged_by("profiles"),
            false,
        )
        .await;
    }
    main.counts.refresh().await.unwrap();
    assert_eq!(main.numbers(), (3, 0, 3), "one more than the limit");
    main.limit_to(6);
    assert_eq!(
        main.refused(INTERACTIVE).await.1,
        "queue full (6 items in flight, limit 6)"
    );
    assert_eq!(
        main.refused(judged_by("profiles")).await.1,
        "judge `profiles` is full (6 tasks unfinished, limit 6)"
    );
    main.limit_to(7);
    drop(main.accepted(INTERACTIVE).await);
    drop(main.accepted(judged_by("profiles")).await);
}

#[tokio::test]
async fn the_numbers_show_each_line_with_its_oldest_task_and_their_own_age() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let main = Counting::new(scratch.store(), "node-a");
        assert!(main.counts.numbers().is_none());
        store_at(store.as_ref(), "g1", &INTERACTIVE, "only:gpu", false).await;
        store_new(store.as_ref(), "j1", &judged_by("profiles"), false).await;
        scratch.set_queued_at("g1", Duration::from_secs(90)).await;
        main.counts.refresh().await.unwrap();
        main.accepted(judged_by("profiles")).await.stored(true);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let numbers = main.counts.numbers().unwrap();
        assert!(numbers.age >= Duration::from_millis(20));
        assert!(numbers.age < Duration::from_secs(20), "{:?}", numbers.age);
        assert_eq!(
            numbers.judges[&judge("profiles")],
            JudgeNumbers {
                unfinished: 2,
                waiting: 2
            }
        );
        assert_eq!(numbers.judges[&judge("other")], JudgeNumbers::default());
        let mut lines: Vec<_> = numbers
            .lines
            .iter()
            .map(|line| {
                let old = line.oldest_age >= Duration::from_secs(90);
                (line.place.to_string(), line.class.as_str(), line.tasks, old)
            })
            .collect();
        lines.sort();
        assert_eq!(
            lines,
            [
                ("main".to_string(), "bulk", 1, false),
                ("only:gpu".to_string(), "interactive", 1, true)
            ],
            "{}",
            scratch.name()
        );
    })
    .await;
}
