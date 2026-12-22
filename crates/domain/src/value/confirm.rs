//! Confirming triggers. A single frame reaching a model's trigger threshold can
//! be the model flickering on one frame rather than the content. With a
//! strategy's `confirm = N`, a frame only counts as a trigger if at least `N`
//! *other* frames within `confirm_window` seconds of it reach the threshold too.
//!
//! Everything here is a pure function of the scores and their times, so a
//! resumed scan reaches the same decisions.

use serde::{Deserialize, Serialize};

/// A strategy's confirmation rule.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Confirm {
    /// Other frames within `window` that must also reach the threshold.
    pub frames: u32,
    /// Seconds either side of the candidate.
    pub window: f64,
}

impl Confirm {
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
