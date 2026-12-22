use apollo_domain::plan::ValueRef;
use apollo_domain::subject::FieldName;
use apollo_domain::task::{SkipReason, StepResult, StepState};
use apollo_proto as pb;

use super::View;
use super::task::error_to_proto;
use super::unit::unit_to_proto;
use super::value::{segment_to_proto, value_to_proto};

/// One step's result. Its value, what fired, its model revision and
/// `low_quality` are sent only once the step is done; a scan's per-sample
/// results only in the FULL view. `field_names` are the task's.
pub(crate) fn step_result_to_proto(
    result: StepResult, field_names: &[FieldName], view: View,
) -> pb::StepResult {
    let StepResult {
        unit,
        step,
        model,
        from,
        state,
        value,
        triggered,
        segments,
        mr1,
        error,
        low_quality,
        ..
    } = result;
    let gated_by = match state.skip_reason() {
        Some(SkipReason::Gated { by }) => by.to_string(),
        None => String::new(),
    };
    let (value, triggered, mr1, low_quality) = match state {
        StepState::Done => (value, triggered, mr1, low_quality),
        _ => (None, Vec::new(), None, false),
    };
    let with_samples = view == View::Full;
    pb::StepResult {
        unit: Some(unit_to_proto(unit, field_names)),
        step: step.into(),
        model: model.into(),
        from: from_to_proto(from),
        state: step_state_to_proto(&state) as i32,
        value: value.map(|value| value_to_proto(value, with_samples)),
        triggered,
        segments: segments.into_iter().map(segment_to_proto).collect(),
        mr1: mr1.unwrap_or_default(),
        error: error.map(error_to_proto),
        low_quality,
        gated_by,
    }
}

/// The step whose value was read; empty for the task's input.
fn from_to_proto(from: ValueRef) -> String {
    match from {
        ValueRef::Input => String::new(),
        other => other.into(),
    }
}

fn step_state_to_proto(state: &StepState) -> pb::StepState {
    match state {
        StepState::Queued => pb::StepState::Queued,
        StepState::Running => pb::StepState::Running,
        StepState::Done => pb::StepState::Done,
        StepState::Failed => pb::StepState::Failed,
        StepState::Skipped(_) => pb::StepState::Skipped,
        StepState::Cancelled => pb::StepState::Cancelled,
    }
}
