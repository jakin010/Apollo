use apollo_domain::place::Place;
use apollo_domain::task::{ErrorKind, Progress, Task, TaskError, TaskKind, TaskState, WorkClass};
use apollo_proto as pb;

use super::View;
use super::judgement::judgement_to_proto;
use super::progress::progress_to_proto;
use super::step_result::step_result_to_proto;

/// A task as `Get`, `Watch` and the other task RPCs return it: its results in
/// the order the task holds them (one per step and unit, in plan order), and
/// its progress with `queue_position` tasks ahead of it. A judge's results, one
/// per text screen, come only in the FULL view.
pub(crate) fn task_to_proto(task: Task, view: View, queue_position: u32) -> pb::Task {
    let progress = Progress::new(&task, queue_position);
    let Task {
        id,
        kind,
        state,
        place,
        request_id,
        revision,
        class,
        judge,
        judgement,
        deadline_at,
        metadata,
        results,
        field_names,
        stopped_by,
        threshold_version,
        error,
        attempts,
        created_at,
        updated_at,
        finished_at,
        ..
    } = task;
    let results = match kind {
        TaskKind::Judge if view != View::Full => Vec::new(),
        TaskKind::Judge | TaskKind::Classify => results,
    };
    pb::Task {
        id,
        kind: task_kind_to_proto(kind) as i32,
        state: task_state_to_proto(state) as i32,
        revision,
        results: results
            .into_iter()
            .map(|result| step_result_to_proto(result, &field_names, view))
            .collect(),
        judgement: judgement.map(judgement_to_proto),
        stopped_by: stopped_by.map(String::from).unwrap_or_default(),
        threshold_version: threshold_version.unwrap_or_default(),
        metadata,
        request_id: request_id.unwrap_or_default(),
        error: error.map(error_to_proto),
        attempts,
        created_at: timestamp(created_at),
        updated_at: timestamp(updated_at),
        finished_at: finished_at.and_then(timestamp),
        progress: Some(progress_to_proto(progress)),
        judge: judge.map(String::from).unwrap_or_default(),
        class: work_class_to_proto(class) as i32,
        deadline_at: deadline_at.and_then(timestamp),
        place: match state {
            TaskState::Queued => place_to_proto(&place),
            _ => String::new(),
        },
    }
}

/// `any`, `main` or the name, whether the task only prefers it or not.
fn place_to_proto(place: &Place) -> String {
    match place.name() {
        Some(name) => name.to_string(),
        None => place.to_string(),
    }
}

fn task_kind_to_proto(kind: TaskKind) -> pb::TaskKind {
    match kind {
        TaskKind::Classify => pb::TaskKind::Classify,
        TaskKind::Judge => pb::TaskKind::Judge,
    }
}

fn work_class_to_proto(class: WorkClass) -> pb::WorkClass {
    match class {
        WorkClass::Interactive => pb::WorkClass::Interactive,
        WorkClass::Bulk => pb::WorkClass::Bulk,
    }
}

/// A request's `class`; UNSPECIFIED counts as INTERACTIVE.
pub(super) fn work_class_from_proto(class: i32) -> Result<WorkClass, String> {
    match pb::WorkClass::try_from(class) {
        Ok(pb::WorkClass::Unspecified | pb::WorkClass::Interactive) => Ok(WorkClass::Interactive),
        Ok(pb::WorkClass::Bulk) => Ok(WorkClass::Bulk),
        Err(_) => Err(format!("`class` {class} is unknown")),
    }
}

/// Unix seconds as a timestamp; unset for 0 (never set) or earlier.
pub(super) fn timestamp(unix_secs: i64) -> Option<pb::Timestamp> {
    (unix_secs > 0).then_some(pb::Timestamp {
        seconds: unix_secs,
        nanos: 0,
    })
}

pub(super) fn task_state_to_proto(s: TaskState) -> pb::TaskState {
    match s {
        TaskState::Queued => pb::TaskState::Queued,
        TaskState::Processing => pb::TaskState::Processing,
        TaskState::Completed => pb::TaskState::Completed,
        TaskState::Failed => pb::TaskState::Failed,
        TaskState::Cancelled => pb::TaskState::Cancelled,
        TaskState::Deleted => pb::TaskState::Deleted,
    }
}

pub(super) fn error_to_proto(e: TaskError) -> pb::Error {
    pb::Error {
        kind: error_kind_to_proto(e.kind) as i32,
        message: e.message,
    }
}

fn error_kind_to_proto(k: ErrorKind) -> pb::ErrorType {
    match k {
        ErrorKind::Unspecified => pb::ErrorType::Unspecified,
        ErrorKind::Fetch => pb::ErrorType::Fetch,
        ErrorKind::Decode => pb::ErrorType::Decode,
        ErrorKind::Inference => pb::ErrorType::Inference,
        ErrorKind::Timeout => pb::ErrorType::Timeout,
        ErrorKind::Cancelled => pb::ErrorType::Cancelled,
        ErrorKind::ModelUnavailable => pb::ErrorType::ModelUnavailable,
        ErrorKind::Internal => pb::ErrorType::Internal,
        ErrorKind::WaitExpired => pb::ErrorType::WaitExpired,
    }
}
