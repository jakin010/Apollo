use serde::{Deserialize, Serialize};

use super::{StepName, StopIf, ValueRef};
use crate::model::ModelName;

/// One model run in a plan: `model` reads `from`, and its result is known by
/// `name`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub name: StepName,
    pub model: ModelName,
    pub from: ValueRef,
    pub stop_if: Option<StopIf>,
}
