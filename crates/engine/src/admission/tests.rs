use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;

use super::{Admission, Reservation};
use crate::error::{EngineError, Overload};
use crate::testing::live::TinyLive;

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
