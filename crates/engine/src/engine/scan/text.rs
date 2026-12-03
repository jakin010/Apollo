//! Reading the text of a video's frames.

use std::sync::atomic::Ordering;

use apollo_domain::{ModelOutput, TextOutput};
use apollo_inference::ModelConfigExt;
use apollo_media::FrameRequest;

use super::frame_scan::scan_seed;
use super::frame_scan_run::FrameScanRun;
use crate::Engine;
use crate::engine::item::with_timeout;
use crate::error::EngineError;

/// Frames extracted per ffmpeg batch for a model that reads text: they are
/// near full size (~3 MB each), and each takes seconds to read, so a few at a
/// time is enough.
const READ_CHUNK: usize = 8;

impl Engine {
    /// A model that reads text, over a video: the frames its strategy's steps
    /// plan (early exit, confirmation and refining work from scores, so they
    /// have nothing to act on), extracted at the size the model reads them at
    /// and read one at a time, each bounded by `timeout`. The model reads one
    /// image at a time anyway, and a frame waiting behind this scan's others
    /// would spend its timeout on their reads. Text repeated on consecutive
    /// frames becomes one timed part. Not checkpointed: an interrupted scan
    /// reads its frames again.
    pub(in crate::engine) async fn run_text_scan(
        &self, scan: &FrameScanRun<'_>,
    ) -> Result<ModelOutput, EngineError> {
        let FrameScanRun {
            task_id,
            idx,
            label,
            handle,
            share,
            info,
            timeout,
            cancel,
            ..
        } = *scan;
        let model = self.model_cfg(label)?;
        let strategy = self.strategy_for(&model)?;
        let (width, height) = model.read_size(info.width, info.height).ok_or_else(|| {
            EngineError::Incompatible(format!(
                "model '{label}' cannot read {}x{} frames (their sides are too far apart)",
                info.width, info.height
            ))
        })?;
        let budget = strategy.max_frames.map(|m| m as usize);
        let mut planner =
            apollo_media::Planner::new(info, &strategy.sampling, budget, scan_seed(task_id, idx));
        let on_timeout = format!("model '{label}' timed out reading a video frame");
        let metrics = self.inner.metrics.model(label);
        let mut read: Vec<(f64, String)> = Vec::new();
        // Held while the step before its probe is read; dropping it cancels.
        let mut _warmup: Option<apollo_media::Warmup> = None;
        while let Some(step) = planner.next_step(share).await? {
            _warmup = planner.upcoming().and_then(|next| share.warm(next));
            for chunk in step.chunks(READ_CHUNK) {
                if cancel.load(Ordering::SeqCst) {
                    return Err(EngineError::Cancelled);
                }
                let requests: Vec<FrameRequest> = chunk.iter().map(FrameRequest::from).collect();
                let frames = share.frames_sized(&requests, width, height).await?;
                for (fref, img) in chunk.iter().zip(frames) {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(EngineError::Cancelled);
                    }
                    let text = with_timeout(timeout, handle.read_image(img), &on_timeout).await?;
                    read.push((fref.timestamp, text));
                    metrics.scan_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        metrics.scans.fetch_add(1, Ordering::Relaxed);
        read.sort_by(|a, b| a.0.total_cmp(&b.0));
        tracing::debug!(model = %label, frames = read.len(), "text scan done");
        Ok(ModelOutput::Text(TextOutput::from_frames(
            read.iter().map(|(at, text)| (*at, text.as_str())),
        )))
    }
}
