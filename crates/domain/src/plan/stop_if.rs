use serde::{Deserialize, Serialize};

use crate::value::Value;

/// The gate on a step: when any of `labels` scores at or above `threshold`,
/// the unit's later stages are skipped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StopIf {
    /// Label ids of the step's model.
    pub labels: Vec<u32>,
    pub threshold: f32,
}

impl StopIf {
    /// Checked on the aggregated scores of a scan; text never triggers.
    pub fn triggered(&self, value: &Value) -> bool {
        value.triggers(&self.labels, self.threshold)
    }
}
