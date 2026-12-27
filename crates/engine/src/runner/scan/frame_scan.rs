use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::{ModelConfig, SamplingKind, StrategyConfig};
use apollo_domain::cancel::CancelToken;
use apollo_domain::{Sample, Scan};
use apollo_media::FrameRef;

use super::scan_checkpoint::ScanCheckpoint;
use super::scan_trigger::ScanTrigger;
use super::scan_view::{ScanAssembly, ScanView};
use super::video::Video;
use crate::blocklist::ListMatcher;
use crate::error::EngineError;
use crate::metrics::ModelMetrics;
use crate::workers::ModelHandle;

/// One image classifier's scan of a video part.
pub(in crate::runner) struct FrameScan<'a> {
    pub(super) label: &'a str,
    pub(super) model: &'a ModelConfig,
    pub(super) strategy: &'a StrategyConfig,
    pub(super) handle: &'a ModelHandle,
    pub(super) video: &'a Video,
    /// The model's square input side; frames are extracted at this size.
    pub(super) input_size: u32,
    /// Per-frame classification deadline.
    pub(super) timeout: Duration,
    pub(super) cancel: &'a CancelToken,
    /// What drives early exit, confirmation and refine.
    pub(super) trigger: Option<ScanTrigger>,
    /// Where classified frames are kept between runs; none keeps nothing.
    pub(super) checkpoint: Option<ScanCheckpoint<'a>>,
    /// Each frame keeps every label's score (a calibration run).
    pub(super) keeps_every_score: bool,
    /// One version of the database list, the same for the whole scan, that
    /// every frame's hash is matched against; without one, a hash left
    /// unmatched fails the scan.
    pub(super) list: Option<&'a dyn ListMatcher>,
    /// Where the scan, its classified frames and an early exit are counted;
    /// none counts nothing.
    pub(super) metrics: Option<Arc<ModelMetrics>>,
}

/// How a [`FrameScan`] ended.
pub(in crate::runner) struct FrameScanEnd {
    pub(in crate::runner) scan: Scan,
    /// False when a hit stopped the scan early.
    pub(in crate::runner) complete: bool,
    /// Whether it started from frames a checkpoint held.
    pub(in crate::runner) resumed: bool,
}

impl<'a> FrameScan<'a> {
    pub(in crate::runner) fn new(
        label: &'a str, model: &'a ModelConfig, strategy: &'a StrategyConfig,
        handle: &'a ModelHandle, video: &'a Video, input_size: u32, cancel: &'a CancelToken,
    ) -> Self {
        Self {
            label,
            model,
            strategy,
            handle,
            video,
            input_size,
            timeout: Duration::from_secs(u64::from(model.timeout)),
            cancel,
            trigger: ScanTrigger::for_scan(strategy, model),
            checkpoint: None,
            keeps_every_score: false,
            list: None,
            metrics: None,
        }
    }

    /// The scan, keeping every label's score of each frame: no threshold,
    /// no `max_results`, no taxonomy child thresholds.
    pub(in crate::runner) fn keeping_every_score(mut self) -> Self {
        self.keeps_every_score = true;
        self
    }

    /// The scan, never stopping early: every planned frame is classified,
    /// whatever the strategy's `early_exit`.
    pub(in crate::runner) fn without_early_exit(mut self) -> Self {
        if let Some(trigger) = &mut self.trigger {
            trigger.stop = false;
        }
        self
    }

    /// The scan, matching every frame's hash against `list`.
    pub(in crate::runner) fn matching(mut self, list: &'a dyn ListMatcher) -> Self {
        self.list = Some(list);
        self
    }

    /// The scan, counted in `metrics`.
    pub(in crate::runner) fn counting(mut self, metrics: Arc<ModelMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// The scan, keeping its classified frames in `checkpoint`, and resuming
    /// from the ones stored there.
    pub(in crate::runner) fn with_checkpoint(mut self, checkpoint: ScanCheckpoint<'a>) -> Self {
        self.checkpoint = Some(checkpoint);
        self
    }

    /// Plans frames per the model's strategy one step at a time and
    /// classifies them, stopping early when a scan label fires (later steps
    /// are then never planned). With the strategy's `confirm`, a frame
    /// reaching the scan threshold only counts once enough frames close to
    /// it agree (frames are sampled there when the plan has none). If
    /// nothing fired and the strategy has `refine` steps, frames around the
    /// ambiguous scores are planned from the results and classified the same
    /// way. Rolls up into a [`Scan`], with the segments where the model's
    /// `trigger` fired, and whether the scan ran to its end (`complete`).
    /// The cancel token is checked before each step and each batch of
    /// frames.
    ///
    /// With a checkpoint, each classified batch is stored there, and a scan
    /// starts from the frames stored under the model's current `mr1`: they
    /// are not classified again, and a scan they already stopped stops
    /// before planning. Frames are planned in the same order on every run,
    /// so their indices match.
    pub(in crate::runner) async fn run(&self) -> Result<FrameScanEnd, EngineError> {
        let Video { info, share, .. } = self.video;
        let budget = self.strategy.max_frames.map(|m| m as usize);
        let mut frames: Vec<Sample> = match &self.checkpoint {
            Some(checkpoint) => checkpoint.load().await?,
            None => Vec::new(),
        };
        let done: HashSet<u32> = frames.iter().map(|f| f.index).collect();
        let resumed = !frames.is_empty();

        // A resumed scan may already have stopped before the interruption
        // (after its checkpoint, before its result was written), or been
        // interrupted while confirming a hit.
        if !frames.is_empty()
            && let Some(t) = self.trigger.as_ref()
        {
            let fired = match t.rule {
                None => frames.iter().any(|f| t.reached(f)),
                Some(_) => {
                    let candidates: Vec<FrameRef> = frames
                        .iter()
                        .filter(|f| t.candidate(f))
                        .map(FrameRef::from_sample)
                        .collect();
                    self.confirm_candidates(&candidates, &mut frames).await?
                }
            };
            if t.stop && fired {
                return Ok(self.end(frames, false, resumed));
            }
        }

        // Plan lazily: a step that needs a probe still running, like scene
        // detection's full decode, is only planned once the steps before it
        // were classified without a hit. Steps that need no probe (or whose
        // probe has finished) join the same batch, so frames still go through
        // ffmpeg and the model together. While a batch is classified, the
        // next step's probe runs in the background; it is cancelled if the
        // scan stops first.
        let mut planner =
            apollo_media::Planner::new(info, &self.strategy.sampling, budget, self.video.seed);
        let mut plan: Vec<FrameRef> = Vec::new();
        let mut stopped = false;
        // Held while the batch before its step is classified; dropping it
        // cancels.
        let mut _warmup: Option<apollo_media::Warmup> = None;
        loop {
            self.check_cancel()?;
            let Some(mut batch) = planner.next_step(share).await? else {
                break;
            };
            while planner.upcoming().is_some_and(|next| share.ready(next))
                && let Some(more) = planner.next_step(share).await?
            {
                batch.extend(more);
            }
            _warmup = planner.upcoming().and_then(|next| share.warm(next));
            let pending: Vec<FrameRef> = batch
                .iter()
                .filter(|f| !done.contains(&f.index))
                .copied()
                .collect();
            tracing::debug!(
                model = %self.label,
                frames = batch.len(),
                resuming_from = batch.len() - pending.len(),
                "frame scan steps planned"
            );
            plan.extend(batch);
            if self.classify_frames(&pending, &mut frames).await? {
                stopped = true;
                break;
            }
        }

        // Look closer around ambiguous scores, once every planned frame is
        // classified. With confirmation, an unconfirmed frame counts as its
        // surroundings here too.
        let has_refine = self
            .strategy
            .sampling
            .iter()
            .any(|s| s.method == SamplingKind::Refine);
        if !stopped
            && has_refine
            && let Some(t) = self.trigger.as_ref()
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
                &self.strategy.sampling,
                &scored,
                t.threshold,
                plan.len() as u32,
                budget.map_or(usize::MAX, |b| b.saturating_sub(plan.len())),
            );
            let pending: Vec<FrameRef> = extra
                .into_iter()
                .filter(|f| !done.contains(&f.index))
                .collect();
            tracing::debug!(model = %self.label, frames = pending.len(), "frame scan refining");
            self.classify_frames(&pending, &mut frames).await?;
        }

        let stats = share.stats();
        tracing::debug!(
            model = %self.label,
            probes_run = stats.probes_run,
            probes_shared = stats.probes_shared,
            frames_decoded = stats.frames_decoded,
            frames_shared = stats.frames_shared,
            "frame scan done (video totals so far)"
        );
        Ok(self.end(frames, !stopped, resumed))
    }

    /// How the scan of `frames` ended, counted as a finished scan, and as an
    /// early exit unless `complete`.
    fn end(&self, frames: Vec<Sample>, complete: bool, resumed: bool) -> FrameScanEnd {
        if let Some(metrics) = &self.metrics {
            metrics.scans.fetch_add(1, Ordering::Relaxed);
            if !complete {
                metrics.scan_early_exits.fetch_add(1, Ordering::Relaxed);
            }
        }
        FrameScanEnd {
            scan: self.assemble(frames),
            complete,
            resumed,
        }
    }

    /// The scan of `frames`: rolled up by the strategy's aggregation, with
    /// the segments where the model's `trigger` labels reach its threshold
    /// (under the strategy's confirmation rule).
    fn assemble(&self, frames: Vec<Sample>) -> Scan {
        let view = ScanView::frames(self.strategy, self.video.info.duration);
        Scan::assemble(frames, &view, self.model.trigger.as_ref())
    }

    pub(super) fn check_cancel(&self) -> Result<(), EngineError> {
        if self.cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        Ok(())
    }
}
