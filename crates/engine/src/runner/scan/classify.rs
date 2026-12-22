//! Classifying a frame scan's frames in batches, and confirming the ones
//! that reach the scan threshold.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use apollo_domain::{DecodedImage, Sample};
use apollo_media::{FrameRef, FrameRequest};

use super::frame_scan::FrameScan;
use crate::error::EngineError;
use crate::ext::ClassificationExt;

/// Frames extracted per ffmpeg batch. The next batch is extracted while the
/// current one is classified.
const EXTRACT_CHUNK: usize = 32;

/// A frame chunk being extracted in the background. Dropping it (early exit,
/// cancellation, error) aborts the extraction, which kills its ffmpeg
/// process.
struct Prefetch(tokio::task::JoinHandle<Result<Vec<Arc<DecodedImage>>, apollo_media::MediaError>>);

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl FrameScan<'_> {
    /// The model's batch size: frames issued together, which the worker
    /// merges into one forward pass.
    fn batch(&self) -> usize {
        self.model.max_concurrent.max(1) as usize
    }

    /// Classifies `pending` frames in order, appending results to `frames`.
    /// Frames are extracted [`EXTRACT_CHUNK`] at a time by one ffmpeg pass at
    /// the model's input size, the next chunk extracted while the current
    /// one is classified; classification goes in worker-sized batches, with
    /// a cancel check before each, each batch stored as one checkpoint.
    /// Returns whether a hit stopped the scan.
    pub(super) async fn classify_frames(
        &self, pending: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<bool, EngineError> {
        let batch = self.batch();
        let trigger = self.trigger.as_ref();
        let chunks: Vec<&[FrameRef]> = pending.chunks(EXTRACT_CHUNK.max(batch)).collect();
        let extract = |chunk: &[FrameRef]| {
            let share = Arc::clone(&self.video.share);
            let input_size = self.input_size;
            let requests: Vec<FrameRequest> = chunk.iter().map(FrameRequest::from).collect();
            Prefetch(tokio::spawn(async move {
                share.frames(&requests, input_size).await
            }))
        };

        let mut next = chunks.first().map(|c| extract(c));
        for (n, chunk) in chunks.iter().enumerate() {
            self.check_cancel()?;
            let images = match next.take() {
                Some(mut prefetch) => (&mut prefetch.0)
                    .await
                    .map_err(|e| EngineError::Join(e.to_string()))??,
                None => break,
            };
            // Start extracting the next chunk while this one is classified.
            next = chunks.get(n + 1).map(|c| extract(c));

            for (refs, imgs) in chunk.chunks(batch).zip(images.chunks(batch)) {
                self.check_cancel()?;
                let (mut classified, failure) = self.classify_batch(refs, imgs).await;
                // Without confirmation the first frame reaching the scan
                // threshold stops the scan; the rest of the batch is not
                // kept.
                let mut stop = false;
                if let Some(t) = trigger.filter(|t| t.stop && t.rule.is_none())
                    && let Some(at) = classified.iter().position(|f| t.reached(f))
                {
                    classified.truncate(at + 1);
                    stop = true;
                }
                // Stored even when a frame failed, so a retry or resume
                // doesn't classify the others again.
                self.save_checkpoint(&classified).await?;
                let candidates: Vec<FrameRef> = match trigger {
                    Some(t) if t.rule.is_some() => classified
                        .iter()
                        .filter(|f| t.candidate(f))
                        .map(FrameRef::from_sample)
                        .collect(),
                    _ => Vec::new(),
                };
                frames.extend(classified);
                if let Some(e) = failure {
                    return Err(e);
                }
                if stop {
                    return Ok(true);
                }
                if let Some(t) = trigger
                    && !candidates.is_empty()
                    && self.confirm_candidates(&candidates, frames).await?
                    && t.stop
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Decides `candidates` (frames that reached the scan threshold) under
    /// the strategy's confirmation rule, first sampling around those the scan
    /// has no frames near (see [`Confirm::targets`](apollo_media::Confirm::targets)).
    /// Returns whether any is confirmed.
    pub(super) async fn confirm_candidates(
        &self, candidates: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<bool, EngineError> {
        let Some(trigger) = self.trigger.as_ref() else {
            return Ok(false);
        };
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
            for t in rule.targets(&self.video.info, c) {
                let near = |u: f64| (u - t.timestamp).abs() <= apollo_media::DEDUPE_TOLERANCE;
                let have = frames.iter().any(|f| f.index == t.index || near(f.start))
                    || targets.iter().any(|x| near(x.timestamp));
                if !have {
                    targets.push(t);
                }
            }
        }
        if !targets.is_empty() {
            tracing::debug!(model = %self.label, frames = targets.len(), "confirming a hit");
            self.classify_refs(&targets, frames).await?;
        }
        Ok(confirmed(frames).contains(&true))
    }

    /// Extracts and classifies `refs` in worker-sized batches, with a cancel
    /// check before each chunk, each batch stored as one checkpoint, and
    /// appends the results to `frames`.
    async fn classify_refs(
        &self, refs: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<(), EngineError> {
        let batch = self.batch();
        for chunk in refs.chunks(EXTRACT_CHUNK.max(batch)) {
            self.check_cancel()?;
            let requests: Vec<FrameRequest> = chunk.iter().map(FrameRequest::from).collect();
            let images = self.video.share.frames(&requests, self.input_size).await?;
            for (refs, imgs) in chunk.chunks(batch).zip(images.chunks(batch)) {
                let (classified, failure) = self.classify_batch(refs, imgs).await;
                self.save_checkpoint(&classified).await?;
                frames.extend(classified);
                if let Some(e) = failure {
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Stores `frames` in the scan's checkpoint, if it has one. Fails only
    /// when the run lost its claim.
    async fn save_checkpoint(&self, frames: &[Sample]) -> Result<(), EngineError> {
        match &self.checkpoint {
            Some(checkpoint) => checkpoint.save(frames).await,
            None => Ok(()),
        }
    }

    /// Classifies one batch of extracted frames, issued concurrently so the
    /// worker merges it into one forward pass; each frame is bounded by the
    /// per-frame timeout. Returns the frames classified before the first
    /// failure, and that failure.
    async fn classify_batch(
        &self, refs: &[FrameRef], imgs: &[Arc<DecodedImage>],
    ) -> (Vec<Sample>, Option<EngineError>) {
        let label = self.label;
        let calls = imgs.iter().map(|img| async {
            tokio::time::timeout(
                self.timeout,
                self.handle.classify_image_with(
                    Arc::clone(img),
                    self.keeps_every_score,
                    self.cancel,
                ),
            )
            .await
            .map_err(|_| {
                EngineError::Timeout(format!(
                    "model '{label}' timed out classifying a video frame"
                ))
            })?
        });
        let results = futures::future::join_all(calls).await;
        if let Some(metrics) = &self.metrics {
            let classified = results.iter().filter(|result| result.is_ok()).count() as u64;
            metrics.scan_frames.fetch_add(classified, Ordering::Relaxed);
        }
        let mut done = Vec::with_capacity(refs.len());
        let mut failure = None;
        for result in results {
            match result {
                Ok(classification) => done.push(classification),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        // A frame saved unmatched would read as one that matched nothing, so
        // none of the batch is kept (a retry classifies it again).
        match self.list {
            Some(list) if !done.is_empty() => match list.match_hashes(done).await {
                Ok(matched) => done = matched,
                Err(e) => return (Vec::new(), Some(e)),
            },
            Some(_) => {}
            None => {
                if let Err(e) = done.refuse_unmatched(label) {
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
