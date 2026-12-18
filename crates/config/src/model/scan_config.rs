use serde::{Deserialize, Serialize};

/// `[models.<label>.scan]` — what a video scan acts on: what stops it early
/// (with the strategy's `early_exit`) and what `confirm` and `refine` look
/// at. Each key falls back to the model's `trigger`; read the result with
/// [`crate::ModelConfig::effective_scan`].
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScanConfig {
    /// Category ids, as in `trigger`.
    #[serde(default)]
    pub labels: Option<Vec<u32>>,
    /// From 0 to 1.
    #[serde(default)]
    pub threshold: Option<f32>,
}
