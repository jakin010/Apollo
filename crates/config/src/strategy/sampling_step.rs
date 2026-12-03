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

impl SamplingStep {
    /// Whether the step has the parameters its method needs, and none that
    /// do nothing for it.
    pub(super) fn check(&self, name: &str, errs: &mut Vec<String>) {
        let required: Vec<(&str, bool)> = match self.method {
            SamplingKind::Fps => vec![("fps", self.fps.is_some())],
            SamplingKind::Uniform => vec![("count", self.count.is_some())],
            SamplingKind::EveryNth => vec![("nth", self.nth.is_some())],
            SamplingKind::Scene => vec![("threshold", self.threshold.is_some())],
            SamplingKind::Refine => vec![
                ("min_score", self.min_score.is_some()),
                ("window", self.window.is_some()),
                ("fps", self.fps.is_some()),
            ],
            SamplingKind::Iframes => vec![],
        };
        for (param, _) in required.iter().filter(|(_, present)| !present) {
            errs.push(format!(
                "strategy '{name}' step {}: method '{:?}' requires '{param}'",
                self.step, self.method
            ));
        }
        if self.random && self.method != SamplingKind::Uniform {
            errs.push(format!(
                "strategy '{name}' step {}: 'random' only applies to method 'uniform'",
                self.step
            ));
        }
        if self.min_gap.is_some() && self.method != SamplingKind::Scene {
            errs.push(format!(
                "strategy '{name}' step {}: 'min_gap' only applies to method 'scene'",
                self.step
            ));
        }
        if let Some(g) = self.min_gap
            && (!g.is_finite() || g < 0.0)
        {
            errs.push(format!(
                "strategy '{name}' step {}: min_gap must be a finite number of seconds >= 0 (got {g})",
                self.step
            ));
        }
        if self.method == SamplingKind::Refine {
            if let Some(m) = self.min_score
                && (!m.is_finite() || !(0.0..1.0).contains(&m))
            {
                errs.push(format!(
                    "strategy '{name}' step {}: min_score must be within 0.0..1.0 (got {m})",
                    self.step
                ));
            }
            if let Some(w) = self.window
                && (!w.is_finite() || w <= 0.0 || w > 60.0)
            {
                errs.push(format!(
                    "strategy '{name}' step {}: window must be > 0 and at most 60 seconds (got {w})",
                    self.step
                ));
            }
            if let Some(f) = self.fps
                && (!f.is_finite() || f <= 0.0 || f > 60.0)
            {
                errs.push(format!(
                    "strategy '{name}' step {}: fps must be > 0 and at most 60 (got {f})",
                    self.step
                ));
            }
        }
        if let SamplingKind::Scene = self.method
            && let Some(t) = self.threshold
            && (!t.is_finite() || !(0.0..=1.0).contains(&t))
        {
            errs.push(format!(
                "strategy '{name}' step {}: scene threshold must be finite and within 0.0..=1.0 (got {t})",
                self.step
            ));
        }
    }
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
