use serde::{Deserialize, Serialize};

use super::{Step, StepName};
use crate::task::StepResult;

/// Steps that run at the same time, after every earlier stage is done.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub steps: Vec<Step>,
}

impl Stage {
    /// The steps that still have to run. `result` finds a step's stored result;
    /// one of another model than the step's doesn't count.
    pub fn unfinished<'r>(
        &self, result: impl Fn(&StepName) -> Option<&'r StepResult>,
    ) -> impl Iterator<Item = &Step> {
        self.steps.iter().filter(move |step| {
            !result(&step.name)
                .is_some_and(|found| found.state.is_finished() && found.model == step.model)
        })
    }
}
