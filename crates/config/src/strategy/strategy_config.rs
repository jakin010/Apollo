use serde::{Deserialize, Serialize};

use super::sampling_step::SamplingStep;
use apollo_domain::Aggregation;

/// `[strategies.<name>]` — how an image-classifier is applied to a video.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyConfig {
    /// How per-frame scores roll up into one video result.
    #[serde(default = "crate::defaults::aggregation")]
    pub aggregation: Aggregation,
    /// Whether this strategy stops as soon as a model's trigger fires. Requires
    /// the model to define `trigger.labels`, else it has no effect.
    #[serde(default)]
    pub early_exit: bool,
    /// Don't trust a single frame: one reaching the model's `trigger`
    /// threshold only counts as a trigger if at least this many *other* frames
    /// within `confirm_window` seconds of it reach it too (frames are sampled
    /// there when the plan has none). An unconfirmed frame doesn't stop the scan
    /// and doesn't flag the video. `0` (the default) trusts single frames.
    #[serde(default)]
    pub confirm: u32,
    /// Seconds either side of a triggering frame that `confirm` looks in.
    #[serde(default = "crate::defaults::confirm_window")]
    pub confirm_window: f64,
    /// Most frames the sampling (and `refine`) steps may classify per video,
    /// for a predictable worst case. Steps take frames in order; the step that
    /// does not fit is thinned (its strongest scene cuts, or an even spread),
    /// and `refine` gets what is left. Frames sampled to `confirm` a trigger
    /// do not count. Unset: no limit beyond the built-in safety cap.
    #[serde(default)]
    pub max_frames: Option<u32>,
    /// Ordered sampling methods (run in `step` order). Must be non-empty.
    #[serde(default)]
    pub sampling: Vec<SamplingStep>,
}
