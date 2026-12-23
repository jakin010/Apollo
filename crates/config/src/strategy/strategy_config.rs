use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::sampling_step::{SamplingKind, SamplingStep};
use apollo_domain::Aggregation;
use apollo_domain::value::Confirm;

/// `[strategies.<name>]` — how an image-classifier is applied to a video.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyConfig {
    /// How per-frame scores roll up into one video result.
    #[serde(default = "crate::config::defaults::aggregation")]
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
    #[serde(default = "crate::config::defaults::confirm_window")]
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

impl StrategyConfig {
    /// Largest `confirm`.
    pub const MAX_CONFIRM: u32 = 8;

    /// The strategy's rule, or `None` when it trusts single frames.
    pub fn confirm(&self) -> Option<Confirm> {
        (self.confirm > 0).then_some(Confirm {
            frames: self.confirm.min(Self::MAX_CONFIRM),
            window: self.confirm_window,
        })
    }

    /// The sampling steps, each on its own and against the others' numbers.
    pub(crate) fn check_sampling(&self, name: &str, errs: &mut Vec<String>) {
        if self.sampling.is_empty() {
            errs.push(format!(
                "strategy '{name}': must define at least one sampling step"
            ));
        }
        let mut seen = BTreeSet::new();
        for s in &self.sampling {
            if !seen.insert(s.step) {
                errs.push(format!("strategy '{name}': duplicate step {}", s.step));
            }
            s.check(name, errs);
        }
    }

    /// The frame limit, `confirm`, and where `refine` steps may stand.
    pub(crate) fn check_limits(&self, name: &str, errs: &mut Vec<String>) {
        if self.max_frames == Some(0) {
            errs.push(format!(
                "strategy '{name}': max_frames must be at least 1 (omit it for no limit)"
            ));
        }
        if self.confirm > Self::MAX_CONFIRM {
            errs.push(format!(
                "strategy '{name}': confirm must be at most {} (got {})",
                Self::MAX_CONFIRM,
                self.confirm
            ));
        }
        let w = self.confirm_window;
        if self.confirm > 0 && (!w.is_finite() || w <= 0.05 || w > 5.0) {
            errs.push(format!(
                "strategy '{name}': confirm_window must be above 0.05 and at most 5 seconds (got {w})"
            ));
        }
        let last_planned = self
            .sampling
            .iter()
            .filter(|s| s.method != SamplingKind::Refine)
            .map(|s| s.step)
            .max();
        for s in self
            .sampling
            .iter()
            .filter(|s| s.method == SamplingKind::Refine)
        {
            if last_planned.is_some_and(|last| s.step < last) {
                errs.push(format!(
                    "strategy '{name}' step {}: a 'refine' step looks at the scores of the other steps, so it must come after all of them",
                    s.step
                ));
            }
        }
    }
}
