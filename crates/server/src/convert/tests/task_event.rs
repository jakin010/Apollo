use std::collections::BTreeMap;

use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState};
use apollo_domain::value::Value;
use apollo_engine::EventKind;
use apollo_engine::webhook::dto::TaskEvent;
use apollo_proto as pb;

use super::judgement::judgement;
use super::step_result::done;
use super::task::judged;
use super::value::scan;
use crate::convert::judgement::judgement_to_proto;
use crate::convert::{View, task_event_to_proto, task_to_proto};

fn event(kind: EventKind, state: TaskState) -> TaskEvent {
    let mut task = Task::new(
        "t1",
        TaskKind::Classify,
        "rev-1",
        RunProfile::Normal,
        Some("alice".into()),
    );
    task.state = state;
    task.metadata = BTreeMap::from([("ref".to_string(), "42".to_string())]);
    task.results = vec![done("nsfw", "nsfw_vit", Value::Scan(scan()))];
    TaskEvent {
        kind,
        task,
        attempt: 3,
        passthrough: BTreeMap::new(),
    }
}

#[test]
fn a_finished_event_carries_the_task_in_the_default_view_with_its_metadata() {
    let event = event(EventKind::Finished, TaskState::Completed);
    let sent = task_event_to_proto(&event, 1_700_000_000);
    assert_eq!(sent.r#type(), pb::TaskEventType::Finished);
    assert_eq!(sent.attempt, 3);
    assert_eq!(
        sent.sent_at,
        Some(pb::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0
        })
    );
    assert!(sent.passthrough.is_empty());
    let task = sent.task.unwrap();
    assert_eq!(task, task_to_proto(event.task, View::Default, 0));
    assert_eq!(task.metadata["ref"], "42");
    assert_eq!(task.state(), pb::TaskState::Completed);
    // The DEFAULT view leaves a scan's samples out.
    let Some(pb::value::Output::Scan(scan)) = task.results[0]
        .value
        .as_ref()
        .and_then(|v| v.output.as_ref())
    else {
        panic!("a scan: {:?}", task.results[0]);
    };
    assert!(scan.samples.is_empty());
    assert!(scan.sample_count > 0);
}

#[test]
fn a_judges_event_carries_its_judgement_and_passthrough_and_no_screen_results() {
    let passthrough = BTreeMap::from([
        ("case".to_string(), "7".to_string()),
        ("empty".to_string(), String::new()),
    ]);
    let event = TaskEvent {
        kind: EventKind::Finished,
        task: judged(),
        attempt: 1,
        passthrough: passthrough.clone(),
    };
    assert!(!event.task.results.is_empty());
    let sent = task_event_to_proto(&event, 1);
    assert_eq!(sent.passthrough, passthrough);
    let task = sent.task.unwrap();
    assert_eq!(task, task_to_proto(event.task, View::Default, 0));
    assert_eq!(task.judgement, Some(judgement_to_proto(judgement())));
    assert_eq!(task.results, []);
    // The judgement's margin and audit probability.
    let shown = format!("{task:?}");
    assert!(!shown.contains("1.8231"), "{shown}");
    assert!(!shown.contains("0.0417"), "{shown}");
}

#[test]
fn a_progress_event_is_typed_progress() {
    let sent = task_event_to_proto(&event(EventKind::Progress, TaskState::Processing), 1);
    assert_eq!(sent.r#type(), pb::TaskEventType::Progress);
    assert_eq!(sent.task.unwrap().state(), pb::TaskState::Processing);
}

#[test]
fn an_event_shows_the_place_of_a_waiting_task_only() {
    for (state, place) in [
        (TaskState::Queued, "any"),
        (TaskState::Processing, ""),
        (TaskState::Failed, ""),
    ] {
        let sent = task_event_to_proto(&event(EventKind::Progress, state), 1);
        assert_eq!(sent.task.unwrap().place, place, "{state:?}");
    }
}
