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
    let admitted = admission.admitted();
    let model = |label: &str| admitted.get(label).copied().unwrap_or(0);
    (admission.in_flight(), model("vit"), model("bert"))
}

#[test]
fn a_task_takes_one_place_overall_and_one_per_model_until_its_reservation_drops() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let both = admission
        .admit(&tiny.live, &labels(&["vit", "bert"]))
        .unwrap();
    assert_eq!(counts(&admission), (1, 1, 1));
    let bert = admission.admit(&tiny.live, &labels(&["bert"])).unwrap();
    assert_eq!(counts(&admission), (2, 1, 2));
    drop(both);
    assert_eq!(counts(&admission), (1, 0, 1));
    drop(bert);
    assert_eq!(counts(&admission), (0, 0, 0));
    assert!(
        admission.admitted().is_empty(),
        "a model at 0 is not listed"
    );
}

#[test]
fn past_max_pending_a_task_is_refused_as_a_full_queue_and_takes_nothing() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let _first = admission.admit(&tiny.live, &labels(&["bert"])).unwrap();
    let _second = admission.admit(&tiny.live, &labels(&["bert"])).unwrap();
    assert_eq!(
        refusal(admission.admit(&tiny.live, &labels(&["bert"]))),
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
    let vit = admission.admit(&tiny.live, &labels(&["vit"])).unwrap();
    assert_eq!(
        refusal(admission.admit(&tiny.live, &labels(&["bert", "vit"]))),
        (
            Overload::Model,
            "model 'vit' has 1 inputs in flight, limit 1".to_string()
        )
    );
    assert_eq!(counts(&admission), (1, 1, 0));
    // Another model still has room, and vit has once its task is done.
    let _bert = admission.admit(&tiny.live, &labels(&["bert"])).unwrap();
    drop(vit);
    let _vit = admission.admit(&tiny.live, &labels(&["vit"])).unwrap();
    assert_eq!(counts(&admission), (2, 1, 1));
}

#[test]
fn without_limits_every_task_is_admitted() {
    let mut tiny = TinyLive::new(LIMITS);
    tiny.live.max_pending = 0;
    let admission = Admission::default();
    let held: Vec<_> = (0..5)
        .map(|_| admission.admit(&tiny.live, &labels(&["bert"])).unwrap())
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
        .map(|_| admission.admit_resumed(&labels(&["vit"])))
        .collect();
    assert_eq!(counts(&admission), (3, 3, 0));
    assert_eq!(
        refusal(admission.admit(&tiny.live, &labels(&["bert"]))).0,
        Overload::Queue
    );
    drop(held);
    assert_eq!(counts(&admission), (0, 0, 0));
}

#[test]
fn a_held_reservation_is_given_back_once_when_its_task_is_released() {
    let tiny = TinyLive::new(LIMITS);
    let admission = Admission::default();
    let reservation = admission.admit(&tiny.live, &labels(&["vit"])).unwrap();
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
                scope.spawn(move || admission.admit(live, &labels(&["vit"])).ok())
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
