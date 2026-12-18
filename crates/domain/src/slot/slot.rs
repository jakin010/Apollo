use serde::{Deserialize, Serialize};

use super::Unit;
use crate::plan::StepName;

/// Where one result of a task lives: a step's run over a unit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Slot {
    Unit { unit: Unit, step: StepName },
}
