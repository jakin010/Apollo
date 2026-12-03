//! Confirming triggers. A single frame reaching a model's trigger threshold can
//! be the model flickering on one frame rather than the content. With a
//! strategy's `confirm = N`, a frame only counts as a trigger if at least `N`
//! *other* frames within `confirm_window` seconds of it reach the threshold too;
//! when the scan has no frames there, [`Confirm::targets`] says where to sample.
//!
//! Everything here is a pure function of the frames and their scores, so a
//! resumed scan reaches the same decisions.

use apollo_config::StrategyConfig;

use super::DEDUPE_TOLERANCE;
use crate::dto::FrameRef;
use crate::ffmpeg::VideoInfo;

/// A strategy's confirmation rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Confirm {
    /// Other frames within `window` that must also reach the threshold.
    pub frames: u32,
    /// Seconds either side of the candidate.
    pub window: f64,
}

impl Confirm {
    /// Frame indices at and above this are confirmation frames: the `j`-th frame
    /// sampled around the frame with index `c` gets
    /// `INDEX_BASE + c * MAX_TARGETS + j`, so a resumed scan recognises the
    /// ones it already has. Planned frames stay far below
    /// ([`super::MAX_PLANNED_FRAMES`]).
    pub const INDEX_BASE: u32 = 1 << 31;

    /// Most frames sampled around one candidate: `confirm` either side, so twice
    /// the largest `confirm` the config allows.
    /// Fixes the indices of stored frames, so it must stay 16.
    pub const MAX_TARGETS: u32 = 2 * StrategyConfig::MAX_CONFIRM;

    /// The strategy's rule, or `None` when it trusts single frames.
    pub fn from_strategy(strategy: &StrategyConfig) -> Option<Self> {
        (strategy.confirm > 0).then_some(Self {
            frames: strategy.confirm.min(Self::MAX_TARGETS / 2),
            window: strategy.confirm_window,
        })
    }

    /// Whether `index` belongs to a frame sampled to confirm another one (such
    /// frames are never candidates themselves, so confirmation does not cascade).
    pub fn is_confirmation_frame(index: u32) -> bool {
        index >= Self::INDEX_BASE
    }

    /// Where to sample to confirm `candidate`: `frames` points either side of it,
    /// evenly spaced out to `window` seconds, kept inside the video and apart from
    /// each other and the candidate. Each carries its derived index.
    pub fn targets(self, info: &VideoInfo, candidate: &FrameRef) -> Vec<FrameRef> {
        let n = self.frames.min(Self::MAX_TARGETS / 2);
        if n == 0 || candidate.is_confirmation() {
            return Vec::new();
        }
        let max_seek = info.max_seek();
        let base = Self::INDEX_BASE + candidate.index.saturating_mul(Self::MAX_TARGETS);
        let mut out: Vec<FrameRef> = Vec::with_capacity(2 * n as usize);
        for k in 1..=n {
            for (side, sign) in [(0, -1.0), (1, 1.0)] {
                let t = (candidate.timestamp + sign * self.window * k as f64 / n as f64)
                    .clamp(0.0, max_seek);
                let clash = (t - candidate.timestamp).abs() <= DEDUPE_TOLERANCE
                    || out
                        .iter()
                        .any(|f| (f.timestamp - t).abs() <= DEDUPE_TOLERANCE);
                if !clash {
                    out.push(FrameRef {
                        index: base + 2 * (k - 1) + side,
                        timestamp: t,
                        keyframe: false,
                    });
                }
            }
        }
        out
    }

    /// Whether the frame `i` of `scored` (timestamp, trigger score) is a confirmed
    /// trigger: it reaches `threshold` and at least `frames` other frames
    /// within `window` seconds do too.
    pub fn is_confirmed(self, scored: &[(f64, f32)], i: usize, threshold: f32) -> bool {
        let (t, score) = scored[i];
        score >= threshold
            && scored
                .iter()
                .enumerate()
                .filter(|&(j, &(u, s))| j != i && (u - t).abs() <= self.window && s >= threshold)
                .count()
                >= self.frames as usize
    }

    /// Whether any frame of `scored` is a confirmed trigger.
    pub fn any_confirmed(self, scored: &[(f64, f32)], threshold: f32) -> bool {
        (0..scored.len()).any(|i| self.is_confirmed(scored, i, threshold))
    }

    /// Trigger scores after confirmation, for the video-level result. A frame at or
    /// above `threshold` that is not confirmed counts as its surroundings: the
    /// highest score below the threshold among the other frames within the window
    /// (0 when there are none). Every other frame keeps its score.
    pub fn confirmed_scores(self, scored: &[(f64, f32)], threshold: f32) -> Vec<f32> {
        (0..scored.len())
            .map(|i| {
                let (t, score) = scored[i];
                if score < threshold || self.is_confirmed(scored, i, threshold) {
                    return score;
                }
                scored
                    .iter()
                    .enumerate()
                    .filter(|&(j, &(u, s))| j != i && (u - t).abs() <= self.window && s < threshold)
                    .map(|(_, &(_, s))| s)
                    .fold(0.0, f32::max)
            })
            .collect()
    }
}
