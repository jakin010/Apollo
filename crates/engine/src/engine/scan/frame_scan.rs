//! Scanning a video's frames with an image classifier.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use apollo_config::{ModelConfig, SamplingKind, StrategyConfig};
use apollo_domain::{ModelOutput, Sample, Scan};
use apollo_media::{FrameRef, FrameRequest};

use super::frame_scan_run::FrameScanRun;
use super::scan_trigger::Trigger;
use crate::Engine;
use crate::error::EngineError;
use crate::ext::ScanExt;

impl Engine {
    /// Image-classifier over a video: plan frames per the model's strategy one
    /// step at a time, skip frames already classified (resume), and classify the
    /// rest, stopping early when a trigger fires (later steps are then never
    /// planned). With the strategy's `confirm`, a frame reaching the
    /// trigger only counts once enough frames close to it agree (frames are
    /// sampled there when the plan has none). If nothing triggers and the
    /// strategy has `refine` steps, frames around the ambiguous scores are
    /// planned from the results and classified the same way. Rolls up into a
    /// `Scan`, with the segments where the trigger fired.
    pub(in crate::engine) async fn run_frame_scan(
        &self, scan: &FrameScanRun<'_>,
    ) -> Result<ModelOutput, EngineError> {
        let FrameScanRun {
            task_id,
            idx,
            label,
            share,
            info,
            ..
        } = *scan;
        let model = self.model_cfg(label)?;
        let strategy = self.strategy_for(&model)?;
        let trigger = Trigger::for_scan(&strategy, &model);
        let scan_metrics = self.inner.metrics.model(label);
        let result = |frames: Vec<Sample>, stopped_early: bool| {
            scan_metrics.scans.fetch_add(1, Ordering::Relaxed);
            if stopped_early {
                scan_metrics
                    .scan_early_exits
                    .fetch_add(1, Ordering::Relaxed);
            }
            Ok(ModelOutput::Scan(Scan::assemble(
                frames,
                strategy.aggregation,
                trigger.as_ref().map(Trigger::flagging),
                info.duration,
            )))
        };

        let budget = strategy.max_frames.map(|m| m as usize);

        // Seed from frames already persisted on a previous run.
        let mut frames = self.inner.storage.load_samples(task_id, idx, label).await?;
        let done_idx: HashSet<u32> = frames.iter().map(|f| f.index).collect();

        // A resumed scan may already have hit its trigger before the interruption
        // (crash after the frame checkpoint, before the result was written), or
        // been interrupted while confirming one.
        if let Some(t) = trigger.as_ref() {
            let fired = match t.rule {
                None => frames.iter().any(|f| t.reached(f)),
                Some(_) => {
                    let candidates: Vec<FrameRef> = frames
                        .iter()
                        .filter(|f| t.candidate(f))
                        .map(frame_ref)
                        .collect();
                    self.confirm_candidates(scan, &model, t, &candidates, &mut frames)
                        .await?
                }
            };
            if t.stop && fired {
                return result(frames, true);
            }
        }

        // Plan lazily: a step that needs a probe still running — like scene
        // detection's full decode — is only planned once the steps before it
        // were classified without a trigger. Steps that need no probe (or whose
        // probe has finished) join the same batch, so frames still go through
        // ffmpeg and the model together. While a batch is classified, the next
        // step's probe runs in the background; it is cancelled if the scan stops
        // first. Indices run on across steps, so a resumed scan plans the same
        // frames and skips the ones it already has.
        let mut planner = apollo_media::Planner::new(
            info,
            &strategy.sampling,
            budget,
            scan_seed(scan.task_id, scan.idx),
        );
        let mut plan: Vec<FrameRef> = Vec::new();
        let mut stopped = false;
        // Held while the batch before its step is classified; dropping it cancels.
        let mut _warmup: Option<apollo_media::Warmup> = None;
        while let Some(mut batch) = planner.next_step(share).await? {
            while planner.upcoming().is_some_and(|next| share.ready(next))
                && let Some(more) = planner.next_step(share).await?
            {
                batch.extend(more);
            }
            _warmup = planner.upcoming().and_then(|next| share.warm(next));
            let pending: Vec<FrameRef> = batch
                .iter()
                .filter(|f| !done_idx.contains(&f.index))
                .copied()
                .collect();
            tracing::debug!(
                model = %label,
                frames = batch.len(),
                resuming_from = batch.len() - pending.len(),
                "frame scan steps planned"
            );
            plan.extend(batch);
            if self
                .classify_frames(scan, &model, trigger.as_ref(), &pending, &mut frames)
                .await?
            {
                stopped = true;
                break;
            }
        }

        // Look closer around ambiguous scores. Planned only once every planned
        // frame is classified, from their stored scores, so a resumed scan plans
        // the same frames and skips the ones it already has. With confirmation,
        // an unconfirmed frame counts as its surroundings here too.
        let has_refine = strategy
            .sampling
            .iter()
            .any(|s| s.method == SamplingKind::Refine);
        if !stopped
            && has_refine
            && let Some(t) = trigger.as_ref()
        {
            let all: Vec<(f64, f32)> = frames.iter().map(|f| (f.start, t.score(f))).collect();
            let effective = match t.rule {
                Some(rule) => rule.confirmed_scores(&all, t.threshold),
                None => all.iter().map(|&(_, s)| s).collect(),
            };
            let by_index: HashMap<u32, f32> = frames
                .iter()
                .zip(effective)
                .map(|(f, score)| (f.index, score))
                .collect();
            let scored: Vec<(FrameRef, f32)> = plan
                .iter()
                .filter_map(|f| by_index.get(&f.index).map(|&score| (*f, score)))
                .collect();
            let extra = apollo_media::Planner::refine(
                info,
                &strategy.sampling,
                &scored,
                t.threshold,
                plan.len() as u32,
                budget.map_or(usize::MAX, |b| b.saturating_sub(plan.len())),
            );
            let pending: Vec<FrameRef> = extra
                .into_iter()
                .filter(|f| !done_idx.contains(&f.index))
                .collect();
            tracing::debug!(model = %label, frames = pending.len(), "frame scan refining");
            self.classify_frames(scan, &model, Some(t), &pending, &mut frames)
                .await?;
        }

        let shared = share.stats();
        tracing::debug!(
            model = %label,
            probes_run = shared.probes_run,
            probes_shared = shared.probes_shared,
            frames_decoded = shared.frames_decoded,
            frames_shared = shared.frames_shared,
            "frame scan done (video totals so far)"
        );
        result(frames, stopped)
    }

    /// Persist classified frames as one checkpoint; a failure is logged, not
    /// fatal (the frames are only re-done on resume).
    pub(super) async fn save_checkpoint(&self, scan: &FrameScanRun<'_>, frames: &[Sample]) {
        // A run that lost its claim writes nothing more; the write is fenced
        // too, so it doesn't land once the claim is gone (taken over, or the
        // task deleted) either.
        if self.lost() {
            return;
        }
        if let Err(e) = self
            .inner
            .storage
            .append_samples(scan.task_id, scan.idx, scan.label, frames, self.fence())
            .await
        {
            tracing::warn!(task = %scan.task_id, model = %scan.label, error = %e, "frame checkpoint failed");
        }
    }

    pub(super) fn strategy_for(&self, model: &ModelConfig) -> Result<StrategyConfig, EngineError> {
        let name = model.video_strategy.as_deref().ok_or_else(|| {
            EngineError::Config("video input requires the model to set video_strategy".into())
        })?;
        self.config()
            .strategies
            .get(name)
            .cloned()
            .ok_or_else(|| EngineError::Config(format!("unknown strategy '{name}'")))
    }
}

/// The seed that places a scan's `random` uniform frames: from its task and
/// item, so a retry, a resume and every model scanning the input plan the
/// same frames (and share them), while an uploader cannot know them before the
/// task exists.
pub(super) fn scan_seed(task_id: &str, idx: usize) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{task_id}:{idx}").as_bytes());
    u64::from_le_bytes(
        digest[..8]
            .try_into()
            .expect("a SHA-256 digest has 32 bytes"),
    )
}

pub(super) fn frame_ref(frame: &Sample) -> FrameRef {
    FrameRef {
        index: frame.index,
        timestamp: frame.start,
        keyframe: false,
    }
}

pub(super) fn frame_requests(refs: &[FrameRef]) -> Vec<FrameRequest> {
    refs.iter()
        .map(|f| FrameRequest {
            timestamp: f.timestamp,
            keyframe: f.keyframe,
        })
        .collect()
}
