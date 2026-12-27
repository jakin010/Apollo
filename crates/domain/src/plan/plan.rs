use serde::{Deserialize, Serialize};

use super::{Stage, Step, StepName, ValueRef};
use crate::model::ModelName;
use crate::task::StepResult;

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

    /// The models the steps run, each once, in step order.
    pub fn models(&self) -> Vec<&ModelName> {
        let mut models: Vec<&ModelName> = Vec::new();
        for step in self.steps() {
            if !models.contains(&&step.model) {
                models.push(&step.model);
            }
        }
        models
    }

    /// The names of [`Plan::models`], which a task is admitted under.
    pub fn model_labels(&self) -> Vec<String> {
        self.models().into_iter().map(ToString::to_string).collect()
    }

    pub fn step(&self, name: &StepName) -> Option<&Step> {
        self.steps().find(|step| &step.name == name)
    }

    /// The model whose output `from` is; `None` for the task's own input.
    pub fn model_read(&self, from: &ValueRef) -> Option<&ModelName> {
        match from {
            ValueRef::Output(source) => self.step(source).map(|step| &step.model),
            ValueRef::Input | ValueRef::InputAudio => None,
        }
    }

    /// The index of the stage that holds the step `name`.
    pub fn stage_of(&self, name: &StepName) -> Option<usize> {
        self.stages
            .iter()
            .position(|stage| stage.steps.iter().any(|step| &step.name == name))
    }

    /// The index of the stage that comes next: the first with an unfinished
    /// step (see [`Stage::unfinished`]). `None` when every step is finished.
    pub fn next_stage<'r>(
        &self, result: impl Fn(&StepName) -> Option<&'r StepResult>,
    ) -> Option<usize> {
        self.stages
            .iter()
            .position(|stage| stage.unfinished(&result).next().is_some())
    }
}
