use apollo_config::{SamplingKind, SamplingStep};

use crate::error::MediaError;
use crate::ffmpeg::VideoInfo;
use crate::sampling::{every_nth, fps, iframes, scene, uniform};
use crate::share::VideoShare;

/// The frames a configured sampling step asks for.
pub(crate) trait SamplingStepExt {
    /// The (unindexed) frames the step selects, as
    /// `(timestamp, priority)`: scene cuts carry their scene score (used to keep the
    /// strongest when a frame budget cannot fit them all); other methods none.
    async fn samples(
        &self, share: &VideoShare, seed: u64,
    ) -> Result<Vec<(f64, Option<f32>)>, MediaError>;

    /// A step's own seed from the scan's, so two random steps of a strategy
    /// differ.
    fn seed(&self, scan_seed: u64) -> u64;
}

impl SamplingStepExt for SamplingStep {
    async fn samples(
        &self, share: &VideoShare, seed: u64,
    ) -> Result<Vec<(f64, Option<f32>)>, MediaError> {
        let info = share.info();
        let plain = |times: Vec<f64>| times.into_iter().map(|t| (t, None)).collect();
        match self.method {
            SamplingKind::Uniform => {
                // A random step's times depend on the scan's seed and the step.
                let seed = self.random.then(|| self.seed(seed));
                Ok(plain(uniform::timestamps(
                    info,
                    req(self.count, "count")?,
                    seed,
                )))
            }
            SamplingKind::Fps => Ok(plain(fps::timestamps(info, req(self.fps, "fps")?)?)),
            SamplingKind::EveryNth => {
                Ok(plain(every_nth::timestamps(info, req(self.nth, "nth")?)?))
            }
            // ffmpeg reports these as absolute presentation times; sampling works
            // relative to the stream start (like `duration` and the other methods).
            SamplingKind::Iframes => Ok(plain(relative(info, iframes::timestamps(share).await?))),
            SamplingKind::Scene => {
                let cuts = scene::cuts(
                    share,
                    req(self.threshold, "threshold")?,
                    self.min_gap.unwrap_or(0.0),
                )
                .await?;
                Ok(cuts
                    .into_iter()
                    .map(|(t, score)| (info.relative(t).max(0.0), Some(score)))
                    .collect())
            }
            // Planned from the scores of the other steps' frames, after they are
            // classified — see [`crate::strategy::refine_plan`].
            SamplingKind::Refine => Ok(Vec::new()),
        }
    }

    fn seed(&self, scan_seed: u64) -> u64 {
        scan_seed ^ u64::from(self.step).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }
}

fn relative(info: &VideoInfo, times: Vec<f64>) -> Vec<f64> {
    times
        .into_iter()
        .map(|t| info.relative(t).max(0.0))
        .collect()
}

fn req<T>(value: Option<T>, name: &str) -> Result<T, MediaError> {
    value.ok_or_else(|| MediaError::MisconfiguredStep(format!("step missing '{name}'")))
}
