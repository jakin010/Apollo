use serde::{Deserialize, Serialize};

/// One sampling step: a method plus its parameters. The required parameter
/// depends on `method` (validated in [`crate::Config::validate`]).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SamplingStep {
    /// Execution order; lower runs first. Unique within a strategy.
    pub step: u32,
    pub method: SamplingKind,
    /// Frames per second (`method = "fps"`, and the density around each
    /// frame `method = "refine"` looks closer at).
    #[serde(default)]
    pub fps: Option<f64>,
    /// Total frames evenly spaced (`method = "uniform"`).
    #[serde(default)]
    pub count: Option<u32>,
    /// `method = "uniform"`: place each frame at a random time within its
    /// stretch of the video instead of at the stretch's midpoint. The times are
    /// fixed per scan — the same on a retry, a resume and for every model
    /// scanning the input — but cannot be known before it is submitted.
    #[serde(default)]
    pub random: bool,
    /// Take every Nth frame (`method = "every_nth"`).
    #[serde(default)]
    pub nth: Option<u32>,
    /// Scene-change score threshold 0..1 (`method = "scene"`).
    #[serde(default)]
    pub threshold: Option<f64>,
    /// Minimum seconds between scene frames (`method = "scene"`): a cut closer
    /// than this to the previously kept cut is skipped. Caps the cost on
    /// fast-cut video. Default 0 (keep every cut).
    #[serde(default)]
    pub min_gap: Option<f64>,
    /// Lowest trigger-label score that counts as ambiguous (`method = "refine"`):
    /// frames scoring from here up to the model's `trigger` threshold get a
    /// closer look.
    #[serde(default)]
    pub min_score: Option<f32>,
    /// Seconds either side of an ambiguous frame to sample (`method = "refine"`).
    #[serde(default)]
    pub window: Option<f64>,
}

/// Frame-sampling method. New methods are added here and in `apollo-media`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplingKind {
    Iframes,
    Fps,
    Uniform,
    EveryNth,
    Scene,
    /// Look closer: after every other step has run, sample densely around the
    /// frames whose trigger-label score was ambiguous. Planned from the scores,
    /// so it must come after all other steps.
    Refine,
}
