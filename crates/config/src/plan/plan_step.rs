use serde::{Deserialize, Serialize};

use super::plan_error::PlanProblem;
use crate::pipeline::StopIf;
use apollo_domain::model::ModelName;
use apollo_domain::plan::{StepName, ValueRef};

/// One step of a `[plans.<name>]` stage: `model` reads `from`, and its result
/// is known by `name`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStep {
    /// Defaults to the model's name.
    #[serde(default)]
    pub name: Option<StepName>,
    pub model: ModelName,
    /// `"input"` (the default) or the name of a step of an earlier stage.
    #[serde(default = "PlanStep::input")]
    pub from: ValueRef,
    /// Skips the unit's later stages when any of `labels` of the step's model
    /// scores at or above `threshold`. A plan step runs one model, so
    /// `stop_if.model` does not apply.
    #[serde(default)]
    pub stop_if: Option<StopIf>,
}

impl PlanStep {
    /// A step that runs `model` on the input, named after it.
    pub fn new(model: ModelName) -> Self {
        Self {
            name: None,
            model,
            from: ValueRef::Input,
            stop_if: None,
        }
    }

    fn input() -> ValueRef {
        ValueRef::Input
    }

    /// The step's `name`, else its model's name.
    pub(super) fn step_name(&self) -> Result<StepName, PlanProblem> {
        match &self.name {
            Some(name) => Ok(name.clone()),
            None => self
                .model
                .as_str()
                .parse()
                .map_err(|error| PlanProblem::NoStepName {
                    model: self.model.clone(),
                    error,
                }),
        }
    }
}
