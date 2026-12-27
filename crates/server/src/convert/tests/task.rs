use std::collections::BTreeMap;

use apollo_domain::slot::Unit;
use apollo_domain::task::{
    ErrorKind, RunProfile, StepState, Task, TaskError, TaskKind, TaskState, WorkClass,
};
use apollo_domain::value::Value;
use apollo_proto as pb;

use super::judgement::judgement;
use super::step_result::{done, gated, queued};
use super::value::{pdq_image, scan};
use crate::convert::judgement::judgement_to_proto;
use crate::convert::{View, task_to_proto};

/// A finished task whose `nsfw` gate fired: a done scan, a done pdq image,
/// and a gated `toxic` step.
fn finished() -> Task {
    let mut task = Task::new(
        "t1",
        TaskKind::Classify,
        "rev-1",
        RunProfile::Normal,
        Some("alice".into()),
    );
    task.state = TaskState::Completed;
    task.request_id = Some("r1".into());
    task.request_hash = Some("hash".into());
    task.metadata = BTreeMap::from([
        ("ref".to_string(), "42".to_string()),
        ("Mixed Case".to_string(), " spaced value ".to_string()),
    ]);
    task.results = vec![
        done("nsfw", "nsfw_vit", Value::Scan(scan())),
        done("pdq", "pdq", pdq_image()),
        gated("toxic", "toxic_text", "nsfw"),
    ];
    task.stopped_by = Some("nsfw".parse().unwrap());
    task.threshold_version = Some(7);
    task.attempts = 2;
    task.created_at = 100;
    task.updated_at = 105;
    task.finished_at = Some(110);
    task
}

fn samples(task: &pb::Task, i: usize) -> usize {
    match task.results[i]
        .value
        .as_ref()
        .and_then(|v| v.output.as_ref())
    {
        Some(pb::value::Output::Scan(s)) => s.samples.len(),
        other => panic!("expected a scan, got {other:?}"),
    }
}

#[test]
fn a_populated_task_carries_every_field_in_each_view() {
    for view in [View::Default, View::Full, View::CurrentThresholds] {
        let pt = task_to_proto(finished(), view, 0);
        assert_eq!(pt.id, "t1", "{view:?}");
        assert_eq!(pt.kind(), pb::TaskKind::Classify);
        assert_eq!(pt.state(), pb::TaskState::Completed);
        assert_eq!(pt.revision, "rev-1");
        assert_eq!(pt.stopped_by, "nsfw");
        assert_eq!(pt.threshold_version, 7);
        assert_eq!(pt.request_id, "r1");
        assert_eq!(pt.attempts, 2);
        assert!(pt.error.is_none());
        assert_eq!(pt.created_at.unwrap().seconds, 100);
        assert_eq!(pt.updated_at.unwrap().seconds, 105);
        assert_eq!(pt.finished_at.unwrap().seconds, 110);
        let order: Vec<(&str, pb::StepState)> = pt
            .results
            .iter()
            .map(|r| (r.step.as_str(), r.state()))
            .collect();
        assert_eq!(
            order,
            [
                ("nsfw", pb::StepState::Done),
                ("pdq", pb::StepState::Done),
                ("toxic", pb::StepState::Skipped),
            ],
            "{view:?}"
        );
        assert_eq!(pt.results[2].gated_by, "nsfw");
        // The pdq output comes in every view.
        let pdq = pt.results[1].value.as_ref().unwrap();
        assert_eq!((pdq.hashes.len(), pdq.matches.len()), (1, 2), "{view:?}");
    }
}

#[test]
fn a_classify_task_is_interactive_without_judge_deadline_or_judgement() {
    let pt = task_to_proto(finished(), View::Full, 0);
    assert_eq!(pt.class(), pb::WorkClass::Interactive);
    assert_eq!(pt.judge, "");
    assert_eq!(pt.deadline_at, None);
    assert_eq!(pt.judgement, None);
}

#[test]
fn a_judge_task_carries_its_judge_class_and_deadline() {
    let mut task = Task::new("j1", TaskKind::Judge, "rev-1", RunProfile::Normal, None);
    task.judge = Some("profiles".parse().unwrap());
    task.class = WorkClass::Bulk;
    task.deadline_at = Some(600);
    let pt = task_to_proto(task, View::Default, 0);
    assert_eq!(pt.kind(), pb::TaskKind::Judge);
    assert_eq!(pt.class(), pb::WorkClass::Bulk);
    assert_eq!(pt.judge, "profiles");
    assert_eq!(
        pt.deadline_at,
        Some(pb::Timestamp {
            seconds: 600,
            nanos: 0
        })
    );
}

/// A completed judge over the field `bio` and a text part, whose screen failed.
pub(super) fn judged() -> Task {
    let mut task = Task::new("j1", TaskKind::Judge, "rev-1", RunProfile::Normal, None);
    task.state = TaskState::Completed;
    task.judgement = Some(judgement());
    task.field_names = vec!["name".parse().unwrap(), "bio".parse().unwrap()];
    let screen = |unit, state| {
        let mut result = queued("toxic", "toxic");
        result.unit = unit;
        result.state = state;
        result
    };
    task.results = vec![
        screen(Unit::Field(1), StepState::Done),
        screen(Unit::Part(0), StepState::Failed),
    ];
    task
}

#[test]
fn a_judges_results_come_only_in_the_full_view_and_its_judgement_and_progress_in_each() {
    for (view, units) in [
        (View::Default, vec![]),
        (View::CurrentThresholds, vec![]),
        (
            View::Full,
            vec![pb::unit::Kind::Field("bio".into()), pb::unit::Kind::Part(0)],
        ),
    ] {
        let pt = task_to_proto(judged(), view, 0);
        let kinds: Vec<_> = pt
            .results
            .into_iter()
            .filter_map(|result| result.unit?.kind)
            .collect();
        assert_eq!(kinds, units, "{view:?}");
        assert_eq!(pt.judgement, Some(judgement_to_proto(judgement())));
        let progress = pt.progress.unwrap();
        assert_eq!((progress.steps_done, progress.steps_total), (2, 2));
    }
}

#[test]
fn results_of_fields_carry_the_names_the_task_has() {
    let mut task = finished();
    task.results = [Unit::Part(0), Unit::Field(0), Unit::Field(1)]
        .map(|unit| {
            let mut result = queued("toxic", "toxic");
            result.unit = unit;
            result
        })
        .into();
    task.field_names = vec!["title".parse().unwrap(), "body".parse().unwrap()];
    let kinds: Vec<_> = task_to_proto(task, View::Default, 0)
        .results
        .into_iter()
        .map(|result| result.unit.and_then(|unit| unit.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            Some(pb::unit::Kind::Part(0)),
            Some(pb::unit::Kind::Field("title".into())),
            Some(pb::unit::Kind::Field("body".into())),
        ]
    );
}

#[test]
fn samples_come_only_in_the_full_view() {
    assert_eq!(samples(&task_to_proto(finished(), View::Default, 0), 0), 0);
    assert_eq!(samples(&task_to_proto(finished(), View::Full, 0), 0), 3);
    assert_eq!(
        samples(&task_to_proto(finished(), View::CurrentThresholds, 0), 0),
        0
    );
}

#[test]
fn metadata_is_echoed_unchanged() {
    let pt = task_to_proto(finished(), View::Default, 0);
    assert_eq!(pt.metadata, finished().metadata);
    let mut bare = finished();
    bare.metadata.clear();
    assert!(task_to_proto(bare, View::Default, 0).metadata.is_empty());
}

#[test]
fn a_queued_task_has_no_finish_time_threshold_version_gate_or_request_id() {
    let mut task = Task::new("t2", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    task.created_at = 100;
    task.updated_at = 100;
    task.results = vec![queued("nsfw", "nsfw"), queued("pdq", "pdq")];
    let pt = task_to_proto(task, View::Default, 4);
    assert_eq!(pt.state(), pb::TaskState::Queued);
    assert_eq!(pt.threshold_version, 0);
    assert_eq!(pt.stopped_by, "");
    assert_eq!(pt.request_id, "");
    assert!(pt.finished_at.is_none());
    let progress = pt.progress.unwrap();
    assert_eq!(
        (
            progress.state(),
            progress.steps_done,
            progress.steps_total,
            progress.queue_position
        ),
        (pb::TaskState::Queued, 0, 2, 4)
    );
}

#[test]
fn a_failed_task_carries_its_error() {
    let mut task = finished();
    task.state = TaskState::Failed;
    task.error = Some(TaskError::fetch("http 404"));
    let error = task_to_proto(task, View::Default, 0).error.unwrap();
    assert_eq!(error.kind(), pb::ErrorType::Fetch);
    assert_eq!(error.message, "http 404");
}

#[test]
fn each_kind_of_error_has_its_own_number_on_the_wire() {
    let kinds = [
        (ErrorKind::Unspecified, 0),
        (ErrorKind::Fetch, 1),
        (ErrorKind::Decode, 2),
        (ErrorKind::Inference, 3),
        (ErrorKind::Timeout, 4),
        (ErrorKind::Cancelled, 5),
        (ErrorKind::ModelUnavailable, 6),
        (ErrorKind::Internal, 7),
        (ErrorKind::WaitExpired, 8),
    ];
    for (kind, number) in kinds {
        let mut task = finished();
        task.state = TaskState::Failed;
        task.error = Some(TaskError::new(kind, "m"));
        let error = task_to_proto(task, View::Default, 0).error.unwrap();
        assert_eq!(error.kind, number, "{kind:?}");
    }
}

#[test]
fn a_task_without_times_sends_no_timestamps() {
    let task = Task::new("t3", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let pt = task_to_proto(task, View::Default, 0);
    assert!(pt.created_at.is_none() && pt.updated_at.is_none() && pt.finished_at.is_none());
    assert!(pt.results.is_empty());
    let progress = pt.progress.unwrap();
    assert_eq!((progress.steps_done, progress.steps_total), (0, 0));
}

#[test]
fn a_cancelled_task_sends_its_cancelled_steps_and_counts_them_done() {
    let mut task = finished();
    task.state = TaskState::Cancelled;
    task.results[1].state = StepState::Cancelled;
    task.results[1].value = None;
    let pt = task_to_proto(task, View::Default, 0);
    assert_eq!(pt.state(), pb::TaskState::Cancelled);
    assert_eq!(pt.results[1].state(), pb::StepState::Cancelled);
    assert!(pt.results[1].value.is_none());
    let progress = pt.progress.unwrap();
    assert_eq!((progress.steps_done, progress.steps_total), (3, 3));
}

#[test]
fn only_a_waiting_task_shows_its_place_and_by_its_name_alone() {
    let shown = |state, place: &str| {
        let mut task = Task::new("t1", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
        task.state = state;
        task.place = place.parse().unwrap();
        task_to_proto(task, View::Default, 0).place
    };
    for (place, name) in [
        ("any", "any"),
        ("main", "main"),
        ("prefer:gpu", "gpu"),
        ("only:gpu", "gpu"),
    ] {
        assert_eq!(shown(TaskState::Queued, place), name);
        for state in [
            TaskState::Processing,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Deleted,
        ] {
            assert_eq!(shown(state, place), "", "{state:?} at {place}");
        }
    }
}
