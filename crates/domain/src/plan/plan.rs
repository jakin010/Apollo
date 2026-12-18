use serde::{Deserialize, Serialize};

use super::{Stage, Step, StepName};

/// The stages a task runs over each unit, in order. Built and type-checked by
/// the config; a plan only holds the result.
///
/// Holds no maps, so it serializes to the same bytes every time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub stages: Vec<Stage>,
}

impl Plan {
    /// Every step, stage by stage.
    pub fn steps(&self) -> impl Iterator<Item = &Step> {
        self.stages.iter().flat_map(|stage| &stage.steps)
    }

    pub fn step(&self, name: &StepName) -> Option<&Step> {
        self.steps().find(|step| &step.name == name)
    }

    /// The index of the stage that holds the step `name`.
    pub fn stage_of(&self, name: &StepName) -> Option<usize> {
        self.stages
            .iter()
            .position(|stage| stage.steps.iter().any(|step| &step.name == name))
    }
}
