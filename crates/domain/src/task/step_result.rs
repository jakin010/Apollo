use serde::{Deserialize, Serialize};

use super::{Basis, StepState, TaskError};
use crate::model::ModelName;
use crate::plan::{StepName, ValueRef};
use crate::slot::{Slot, Unit};
use crate::value::{Segment, Value};

/// The result of one step over one unit of a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepResult {
    pub unit: Unit,
    pub step: StepName,
    /// The model the step runs, as configured.
    pub model: ModelName,
    /// What the step reads: the task's input or an earlier step's value.
    pub from: ValueRef,
    pub state: StepState,
    /// Present only when `state` is `Done`.
    pub value: Option<Value>,
    /// The label ids the model fired on, sorted and distinct, worked out
    /// against the thresholds the task finished under. Empty unless `state`
    /// is `Done`.
    pub triggered: Vec<u32>,
    /// For a scan: the stretches where a trigger label reached its threshold.
    pub segments: Vec<Segment>,
    /// The model revision the value was made under; set when `state` is
    /// `Done`.
    pub mr1: Option<String>,
    /// Present only when `state` is `Failed`.
    pub error: Option<TaskError>,
    /// From a `pdq` model, when `state` is `Done`: no usable hash could be
    /// made of the input, so it matched nothing because it was not checked.
    pub low_quality: bool,
    /// Lowercase-hex BLAKE3 of what the step read (the content, or the
    /// derived value it classified), once it is known.
    pub content_hash: Option<String>,
    /// Set with the value: false when a scan stopped early, true otherwise.
    pub complete: bool,
    /// From the task's `RunProfile`; `None` for a normal run.
    pub basis: Option<Basis>,
    /// Times the step was run again over this unit after a transient
    /// failure (the `results.retries` column).
    pub retries: u32,
}

impl StepResult {
    /// A step over a unit that has not started.
    pub fn queued(unit: Unit, step: StepName, model: ModelName, from: ValueRef) -> Self {
        Self {
            unit,
            step,
            model,
            from,
            state: StepState::Queued,
            value: None,
            triggered: Vec::new(),
            segments: Vec::new(),
            mr1: None,
            error: None,
            low_quality: false,
            content_hash: None,
            complete: false,
            basis: None,
            retries: 0,
        }
    }

    /// Where this result lives in its task.
    pub fn slot(&self) -> Slot {
        Slot::Unit {
            unit: self.unit,
            step: self.step.clone(),
        }
    }
}
