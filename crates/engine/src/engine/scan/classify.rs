//! Classifying a scan's frames in batches, and confirming the ones that
//! trigger.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use apollo_config::ModelConfig;
use apollo_domain::{DecodedImage, Sample};
use apollo_media::{FrameRef, FrameRequest};

use super::frame_scan_run::FrameScanRun;
use super::scan_trigger::ScanTrigger;
use crate::Engine;
use crate::engine::item::with_timeout;
use crate::error::EngineError;
use crate::ext::ClassificationExt;

/// Frames extracted per ffmpeg batch. The next batch is extracted while the
/// current one is classified.
const EXTRACT_CHUNK: usize = 32;

/// A frame chunk being extracted in the background. Dropping it (early exit,
/// cancellation, error) aborts the extraction, which kills its ffmpeg process.
struct Prefetch(tokio::task::JoinHandle<Result<Vec<Arc<DecodedImage>>, apollo_media::MediaError>>);

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Engine {
    /// Classify `pending` frames in order, appending results to `frames`.
    /// Frames are extracted [`EXTRACT_CHUNK`] at a time by one ffmpeg pass at the
    /// model's input size, the next chunk extracted while the current one is
    /// classified; classification goes in worker-sized batches, each persisted as
    /// one checkpoint. Returns whether a trigger fired and stopped the scan.
    pub(super) async fn classify_frames(
        &self, scan: &FrameScanRun<'_>, model: &ModelConfig, trigger: Option<&ScanTrigger>,
        pending: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<bool, EngineError> {
        let FrameScanRun {
            share,
            input_size,
            cancel,
            ..
        } = *scan;
        let batch = model.max_concurrent.max(1) as usize;

        let chunks: Vec<&[FrameRef]> = pending.chunks(EXTRACT_CHUNK.max(batch)).collect();
        let extract = |chunk: &[FrameRef]| {
            let share = Arc::clone(share);
            let requests: Vec<FrameRequest> = chunk.iter().map(FrameRequest::from).collect();
            Prefetch(tokio::spawn(async move {
                share.frames(&requests, input_size).await
            }))
        };

        let mut next = chunks.first().map(|c| extract(c));
        for (n, chunk) in chunks.iter().enumerate() {
            // Cancellation checkpoint between extraction chunks.
            if cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Cancelled);
            }
            let images = match next.take() {
                Some(mut prefetch) => (&mut prefetch.0)
                    .await
                    .map_err(|e| EngineError::Join(e.to_string()))??,
                None => break,
            };
            // Start extracting the next chunk while this one is classified.
            next = chunks.get(n + 1).map(|c| extract(c));

            for (refs, imgs) in chunk.chunks(batch).zip(images.chunks(batch)) {
                if cancel.load(Ordering::SeqCst) {
                    return Err(EngineError::Cancelled);
                }
                let (mut checkpoint, failure) = self.classify_batch(scan, refs, imgs).await;
                // Without confirmation the first frame reaching the trigger stops
                // the scan; the rest of the batch is not kept.
                let mut stop = false;
                if let Some(t) = trigger.filter(|t| t.stop && t.rule.is_none())
                    && let Some(at) = checkpoint.iter().position(|f| t.reached(f))
                {
                    checkpoint.truncate(at + 1);
                    stop = true;
                }
                // Persist what this batch produced, even if a frame failed, so a
                // retry or resume does not redo it.
                self.save_checkpoint(scan, &checkpoint).await;
                let candidates: Vec<FrameRef> = match trigger {
                    Some(t) if t.rule.is_some() => checkpoint
                        .iter()
                        .filter(|f| t.candidate(f))
                        .map(FrameRef::from_sample)
                        .collect(),
                    _ => Vec::new(),
                };
                frames.extend(checkpoint);
                if let Some(e) = failure {
                    return Err(e);
                }
                if stop {
                    return Ok(true);
                }
                if let Some(t) = trigger
                    && !candidates.is_empty()
                    && self
                        .confirm_candidates(scan, model, t, &candidates, frames)
                        .await?
                    && t.stop
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Decide `candidates` (frames that reached the trigger) under the strategy's
    /// confirmation rule, first sampling around those the scan has no frames
    /// near (see [`Confirm::targets`](apollo_media::Confirm::targets); frames
    /// already classified, e.g. before a resume, are reused). Returns whether
    /// any is confirmed.
    pub(super) async fn confirm_candidates(
        &self, scan: &FrameScanRun<'_>, model: &ModelConfig, trigger: &ScanTrigger,
        candidates: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<bool, EngineError> {
        let Some(rule) = trigger.rule else {
            return Ok(false);
        };
        // Which candidates the frames so far already confirm.
        let confirmed = |frames: &[Sample]| -> Vec<bool> {
            let scored: Vec<(f64, f32)> =
                frames.iter().map(|f| (f.start, trigger.score(f))).collect();
            candidates
                .iter()
                .map(|c| {
                    frames
                        .iter()
                        .position(|f| f.index == c.index)
                        .is_some_and(|i| rule.is_confirmed(&scored, i, trigger.threshold))
                })
                .collect()
        };
        let before = confirmed(frames);
        if trigger.stop && before.contains(&true) {
            return Ok(true);
        }

        // Sample around the others, where the scan has no frames yet.
        let mut targets: Vec<FrameRef> = Vec::new();
        for (c, _) in candidates.iter().zip(&before).filter(|(_, done)| !**done) {
            for t in rule.targets(scan.info, c) {
                let near = |u: f64| (u - t.timestamp).abs() <= apollo_media::DEDUPE_TOLERANCE;
                let have = frames.iter().any(|f| f.index == t.index || near(f.start))
                    || targets.iter().any(|x| near(x.timestamp));
                if !have {
                    targets.push(t);
                }
            }
        }
        if !targets.is_empty() {
            tracing::debug!(model = %scan.label, frames = targets.len(), "confirming a trigger");
            self.classify_refs(scan, model, &targets, frames).await?;
        }
        Ok(confirmed(frames).contains(&true))
    }

    /// Extract and classify `refs` (in worker-sized batches, each persisted as a
    /// checkpoint), appending the results to `frames`.
    async fn classify_refs(
        &self, scan: &FrameScanRun<'_>, model: &ModelConfig, refs: &[FrameRef],
        frames: &mut Vec<Sample>,
    ) -> Result<(), EngineError> {
        let batch = model.max_concurrent.max(1) as usize;
        for chunk in refs.chunks(EXTRACT_CHUNK.max(batch)) {
            if scan.cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Cancelled);
            }
            let requests: Vec<FrameRequest> = chunk.iter().map(FrameRequest::from).collect();
            let images = scan.share.frames(&requests, scan.input_size).await?;
            for (refs, imgs) in chunk.chunks(batch).zip(images.chunks(batch)) {
                let (checkpoint, failure) = self.classify_batch(scan, refs, imgs).await;
                self.save_checkpoint(scan, &checkpoint).await;
                frames.extend(checkpoint);
                if let Some(e) = failure {
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Classify one batch of extracted frames, issued concurrently so the worker
    /// merges it into one forward pass; each frame is bounded by the per-frame
    /// timeout. Returns the frames classified before the first failure, and that
    /// failure.
    async fn classify_batch(
        &self, scan: &FrameScanRun<'_>, refs: &[FrameRef], imgs: &[Arc<DecodedImage>],
    ) -> (Vec<Sample>, Option<EngineError>) {
        let timeout_msg = format!("model '{}' timed out classifying a video frame", scan.label);
        let calls = imgs.iter().map(|img| {
            with_timeout(
                scan.timeout,
                scan.handle.classify_image(Arc::clone(img)),
                &timeout_msg,
            )
        });
        let results = futures::future::join_all(calls).await;
        let classified = results.iter().filter(|r| r.is_ok()).count() as u64;
        self.inner
            .metrics
            .model(scan.label)
            .scan_frames
            .fetch_add(classified, Ordering::Relaxed);
        let mut done = Vec::with_capacity(refs.len());
        let mut failure = None;
        for res in results {
            match res {
                Ok(classification) => done.push(classification),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        // Frames are only kept matched: a frame saved unmatched would read
        // as one that matched nothing, so none of the batch is saved (a
        // retry classifies it again).
        match scan.blocklist {
            Some(list) if !done.is_empty() => match list.match_hashes(done).await {
                Ok(matched) => done = matched,
                Err(e) => return (Vec::new(), Some(e)),
            },
            Some(_) => {}
            None => {
                if let Err(e) = done.iter().try_for_each(|c| c.refuse_unmatched(scan.label)) {
                    return (Vec::new(), Some(e));
                }
            }
        }
        let out = refs
            .iter()
            .zip(done)
            .map(|(fref, c)| Sample::frame(fref.index, fref.timestamp, c))
            .collect();
        (out, failure)
    }
}
