use apollo_domain::plan::{Stage, StepName};
use apollo_domain::task::{SkipReason, StepResult, StepState};

/// A step whose `stop_if` fired on its result: the unit's later stages are
/// skipped, as gated by it.
pub(super) struct StopIfGate {
    by: StepName,
}

impl StopIfGate {
    /// The first step of `stage`, in plan order, whose `stop_if` fires on its
    /// done result; `None` when none does. A step that failed, was skipped or
    /// gave no value gates nothing. `result` finds a step's result in the
    /// unit.
    pub(super) fn of_stage<'r>(
        stage: &Stage, result: impl Fn(&StepName) -> Option<&'r StepResult>,
    ) -> Option<Self> {
        stage.steps.iter().find_map(|step| {
            let stop_if = step.stop_if.as_ref()?;
            let result = result(&step.name)?;
            let value = result.value.as_ref()?;
            (result.state == StepState::Done && stop_if.triggered(value)).then(|| Self {
                by: step.name.clone(),
            })
        })
    }

    pub(super) fn by(&self) -> &StepName {
        &self.by
    }

    /// The `queued` result of a later step as this gate skips it.
    pub(super) fn skipped(&self, mut queued: StepResult) -> StepResult {
        queued.state = StepState::Skipped(SkipReason::Gated {
            by: self.by.clone(),
        });
        queued
    }
}
