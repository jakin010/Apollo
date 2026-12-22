use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::{ModelConfig, StrategyConfig};
use apollo_domain::TextOutput;
use apollo_domain::cancel::CancelToken;
use apollo_inference::ModelConfigExt;
use apollo_media::FrameRequest;

use super::video::Video;
use crate::error::EngineError;
use crate::metrics::ModelMetrics;
use crate::workers::ModelHandle;

/// Frames extracted per ffmpeg batch for a model that reads text: they are
/// near full size (~3 MB each), and each takes seconds to read, so a few at
/// a time is enough.
const READ_CHUNK: usize = 8;

/// A model that reads text, over a video part.
pub(in crate::runner) struct TextScan<'a> {
    label: &'a str,
    model: &'a ModelConfig,
    strategy: &'a StrategyConfig,
    handle: &'a ModelHandle,
    video: &'a Video,
    cancel: &'a CancelToken,
    /// Where the scan and its read frames are counted; none counts nothing.
    metrics: Option<Arc<ModelMetrics>>,
}

impl<'a> TextScan<'a> {
    pub(in crate::runner) fn new(
        label: &'a str, model: &'a ModelConfig, strategy: &'a StrategyConfig,
        handle: &'a ModelHandle, video: &'a Video, cancel: &'a CancelToken,
    ) -> Self {
        Self {
            label,
            model,
            strategy,
            handle,
            video,
            cancel,
            metrics: None,
        }
    }

    /// The scan, counted in `metrics`.
    pub(in crate::runner) fn counting(mut self, metrics: Arc<ModelMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Reads the frames the strategy's steps plan (early exit, confirmation
    /// and refine work from scores, so they have nothing to act on),
    /// extracted at the size the model reads them at and read one at a
    /// time, each bounded by the model's `timeout`. The model reads one
    /// image at a time anyway, and a frame waiting behind this scan's others
    /// would spend its timeout on their reads. Text repeated on consecutive
    /// frames becomes one timed part. The cancel token is checked before
    /// each frame.
    pub(in crate::runner) async fn run(&self) -> Result<TextOutput, EngineError> {
        let Video {
            info, share, seed, ..
        } = self.video;
        let label = self.label;
        let (width, height) = self
            .model
            .read_size(info.width, info.height)
            .ok_or_else(|| {
                EngineError::Incompatible(format!(
                    "model '{label}' cannot read {}x{} frames (their sides are too far apart)",
                    info.width, info.height
                ))
            })?;
        let timeout = Duration::from_secs(u64::from(self.model.timeout));
        let budget = self.strategy.max_frames.map(|m| m as usize);
        let mut planner = apollo_media::Planner::new(info, &self.strategy.sampling, budget, *seed);
        let mut read: Vec<(f64, String)> = Vec::new();
        // Held while the step before its probe is read; dropping it cancels.
        let mut _warmup: Option<apollo_media::Warmup> = None;
        loop {
            self.check_cancel()?;
            let Some(step) = planner.next_step(share).await? else {
                break;
            };
            _warmup = planner.upcoming().and_then(|next| share.warm(next));
            for chunk in step.chunks(READ_CHUNK) {
                self.check_cancel()?;
                let requests: Vec<FrameRequest> = chunk.iter().map(FrameRequest::from).collect();
                let frames = share.frames_sized(&requests, width, height).await?;
                for (fref, image) in chunk.iter().zip(frames) {
                    self.check_cancel()?;
                    let text =
                        tokio::time::timeout(timeout, self.handle.read_image(image, self.cancel))
                            .await
                            .map_err(|_| {
                                EngineError::Timeout(format!(
                                    "model '{label}' timed out reading a video frame"
                                ))
                            })??;
                    read.push((fref.timestamp, text));
                    if let Some(metrics) = &self.metrics {
                        metrics.scan_frames.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        if let Some(metrics) = &self.metrics {
            metrics.scans.fetch_add(1, Ordering::Relaxed);
        }
        read.sort_by(|a, b| a.0.total_cmp(&b.0));
        tracing::debug!(model = %label, frames = read.len(), "text scan done");
        Ok(TextOutput::from_frames(
            read.iter().map(|(at, text)| (*at, text.as_str())),
        ))
    }

    fn check_cancel(&self) -> Result<(), EngineError> {
        if self.cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        Ok(())
    }
}
