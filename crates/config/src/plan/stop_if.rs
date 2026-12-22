use serde::{Deserialize, Serialize};

/// A plan step's gate: skip the unit's later stages when any of `labels` of
/// the step's model scores at or above `threshold` (on the aggregated result
/// for a video scan).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StopIf {
    /// Read only to refuse it: a plan step runs one model, so the gate checks
    /// that one.
    #[serde(default)]
    pub model: Option<String>,
    pub labels: Vec<u32>,
    #[serde(default = "crate::config::defaults::trigger_threshold")]
    pub threshold: f32,
}
