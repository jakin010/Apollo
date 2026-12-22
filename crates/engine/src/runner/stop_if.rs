use apollo_domain::plan::{Stage, Step, StepName};
use apollo_domain::task::{SkipReason, StepResult, StepState};

use super::part_run::PartRun;

/// A step whose `stop_if` fired on its result: the unit's later stages are
/// skipped, as gated by it.
pub(super) struct StopIfGate {
    by: StepName,
}

impl StopIfGate {
    /// The first step of `stage`, in plan order, whose `stop_if` fires on its
    /// done result in `part`; `None` when none does. A step that failed, was
    /// skipped or gave no value gates nothing.
    pub(super) fn of_stage(stage: &Stage, part: &PartRun<'_>) -> Option<Self> {
        stage.steps.iter().find_map(|step| {
            let stop_if = step.stop_if.as_ref()?;
            let result = part.result(&step.name)?;
            let value = result.value.as_ref()?;
            (result.state == StepState::Done && stop_if.triggered(value)).then(|| Self {
                by: step.name.clone(),
            })
        })
    }

    pub(super) fn by(&self) -> &StepName {
        &self.by
    }

    /// `step`'s result in `part` as this gate skips it.
    pub(super) fn skipped(&self, part: &PartRun<'_>, step: &Step) -> StepResult {
        let mut result = part.queued(step);
        result.state = StepState::Skipped(SkipReason::Gated {
            by: self.by.clone(),
        });
        result
    }
}
