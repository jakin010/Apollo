use apollo_config::StrategyConfig;
use apollo_domain::value::Confirm;

use crate::dto::FrameRef;
use crate::ffmpeg::VideoInfo;
use crate::strategy::DEDUPE_TOLERANCE;

/// Where a scan samples to confirm a trigger, and how it numbers those frames.
pub trait ConfirmExt {
    /// Frame indices at and above this are confirmation frames: the `j`-th frame
    /// sampled around the frame with index `c` gets
    /// `INDEX_BASE + c * MAX_TARGETS + j`, so a resumed scan recognises the
    /// ones it already has. Planned frames stay far below
    /// ([`crate::MAX_PLANNED_FRAMES`]).
    const INDEX_BASE: u32;

    /// Most frames sampled around one candidate: `confirm` either side, so twice
    /// the largest `confirm` the config allows.
    /// Fixes the indices of stored frames, so it must stay 16.
    const MAX_TARGETS: u32;

    /// Whether `index` belongs to a frame sampled to confirm another one (such
    /// frames are never candidates themselves, so confirmation does not cascade).
    fn is_confirmation_frame(index: u32) -> bool;

    /// Where to sample to confirm `candidate`: `frames` points either side of it,
    /// evenly spaced out to `window` seconds, kept inside the video and apart from
    /// each other and the candidate. Each carries its derived index.
    fn targets(self, info: &VideoInfo, candidate: &FrameRef) -> Vec<FrameRef>;
}

impl ConfirmExt for Confirm {
    const INDEX_BASE: u32 = 1 << 31;
    const MAX_TARGETS: u32 = 2 * StrategyConfig::MAX_CONFIRM;

    fn is_confirmation_frame(index: u32) -> bool {
        index >= Self::INDEX_BASE
    }

    fn targets(self, info: &VideoInfo, candidate: &FrameRef) -> Vec<FrameRef> {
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
}
