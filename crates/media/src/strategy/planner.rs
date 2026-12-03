use std::cmp::Ordering;

use apollo_config::{SamplingKind, SamplingStep};

use super::DEDUPE_TOLERANCE;
use super::picker::Picker;
use crate::dto::FrameRef;
use crate::error::MediaError;
use crate::ext::SamplingStepExt;
use crate::ffmpeg::VideoInfo;
use crate::share::VideoShare;

/// Upper bound on frames planned for one video. Keyframe and scene lists come
/// from the (untrusted) file, so the plan is capped rather than allowed to grow
/// without limit. One hour at 5 fps is 18 000 frames.
pub const MAX_PLANNED_FRAMES: usize = 100_000;

/// Plans a strategy's sampling steps one at a time, in `step` order, so a step's
/// frames — and any ffmpeg probe they need, like the full decode behind scene
/// detection — are only worked out once a scan actually reaches that step.
/// `refine` steps are left out ([`Planner::refine`]).
///
/// Frames close to one an earlier step chose are skipped, and indices run on
/// across steps in processing order, exactly as planning everything up front
/// would give: the result depends only on the video, the steps and the scan's
/// `seed` (which places `random` uniform frames), so a resumed scan plans the
/// same frames.
///
/// `budget` caps the frames planned ([`MAX_PLANNED_FRAMES`] always applies).
/// Steps take frames in order; the step that does not fit is thinned to what is
/// left — keeping its strongest scene cuts, or otherwise spreading its frames
/// evenly across the video — and later steps get none.
pub struct Planner {
    steps: Vec<SamplingStep>,
    seed: u64,
    next: usize,
    max_seek: f64,
    remaining: usize,
    picker: Picker,
}

impl Planner {
    pub fn new(info: &VideoInfo, steps: &[SamplingStep], budget: Option<usize>, seed: u64) -> Self {
        let mut steps: Vec<SamplingStep> = steps
            .iter()
            .filter(|s| s.method != SamplingKind::Refine)
            .cloned()
            .collect();
        steps.sort_by_key(|s| s.step);
        Self {
            steps,
            seed,
            next: 0,
            max_seek: info.max_seek(),
            remaining: budget.map_or(MAX_PLANNED_FRAMES, |b| b.min(MAX_PLANNED_FRAMES)),
            picker: Picker::default(),
        }
    }

    /// The step the next [`Planner::next_step`] call plans, if there is one
    /// and budget left for it (to start its probe early).
    pub fn upcoming(&self) -> Option<&SamplingStep> {
        self.steps.get(self.next).filter(|_| self.remaining > 0)
    }

    /// Frames planned so far — also the index the next one gets.
    pub fn planned(&self) -> usize {
        self.picker.len()
    }

    /// Plan the next step: its new frames in processing order, indexed after
    /// those already planned (possibly none, when they all duplicate earlier
    /// frames). `None` once every step is planned or the budget is spent.
    pub async fn next_step(
        &mut self, share: &VideoShare,
    ) -> Result<Option<Vec<FrameRef>>, MediaError> {
        if self.remaining == 0 || self.next >= self.steps.len() {
            return Ok(None);
        }
        let step = &self.steps[self.next];
        self.next += 1;
        let mut samples: Vec<(f64, Option<f32>)> = step
            .samples(share, self.seed)
            .await?
            .into_iter()
            .filter(|(t, _)| t.is_finite())
            .map(|(t, score)| (t.clamp(0.0, self.max_seek), score))
            .collect();
        samples.sort_by(|a, b| cmp_f64(&a.0, &b.0));
        // What this step would add: not near an earlier step's frame or another
        // of its own (time order, so only the previous one can be near).
        let mut fresh: Vec<(f64, Option<f32>)> = Vec::new();
        for (t, score) in samples {
            let near_last = fresh
                .last()
                .is_some_and(|&(u, _)| t - u <= DEDUPE_TOLERANCE);
            if !near_last && !self.picker.is_dup(t) {
                fresh.push((t, score));
            }
        }
        let keyframe = step.method == SamplingKind::Iframes;
        let kept = within_budget(fresh, self.remaining);
        self.remaining -= kept.len();
        let first = self.picker.len();
        for (t, _) in kept {
            self.picker.add(t, keyframe);
        }
        Ok(Some(self.picker.since(first)))
    }

    /// Frames the strategy's `refine` steps add once every planned frame has been
    /// classified without a trigger: for each planned frame whose trigger score is
    /// ambiguous (`min_score <= score < threshold`), frames every `1 / fps` seconds
    /// within `window` seconds either side.
    ///
    /// `scored` holds the planned frames with their trigger score
    /// ([`apollo_domain::Classification::trigger_score`]). At most `limit` frames are added: the most ambiguous
    /// frames (highest score) are looked at first, nearest frames first. New frames
    /// skip anything within [`DEDUPE_TOLERANCE`] of a planned frame or of each
    /// other and are indexed from `next_index` in that order. A pure function of its
    /// inputs, so a resumed scan plans exactly the same frames.
    pub fn refine(
        info: &VideoInfo, steps: &[SamplingStep], scored: &[(FrameRef, f32)], threshold: f32,
        next_index: u32, limit: usize,
    ) -> Vec<FrameRef> {
        let max_seek = info.max_seek();
        let limit = limit.min(MAX_PLANNED_FRAMES.saturating_sub(scored.len()));
        let mut picker = Picker::default();
        for (frame, _) in scored {
            picker.seed(frame.timestamp);
        }
        let mut refine: Vec<&SamplingStep> = steps
            .iter()
            .filter(|s| s.method == SamplingKind::Refine)
            .collect();
        refine.sort_by_key(|s| s.step);

        'steps: for step in refine {
            let (Some(min_score), Some(window), Some(fps)) =
                (step.min_score, step.window, step.fps)
            else {
                continue;
            };
            if fps.is_nan() || window.is_nan() || fps <= 0.0 || window <= 0.0 {
                continue;
            }
            let reach = (window * fps).floor() as i64;
            let mut anchors: Vec<(f64, f32)> = scored
                .iter()
                .filter(|(_, score)| (min_score..threshold).contains(score))
                .map(|(frame, score)| (frame.timestamp, *score))
                .collect();
            anchors.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(Ordering::Equal)
                    .then(cmp_f64(&a.0, &b.0))
            });
            for (anchor, _) in anchors {
                for k in 1..=reach {
                    for sign in [-1.0, 1.0] {
                        if picker.len() >= limit {
                            break 'steps;
                        }
                        let t = anchor + sign * k as f64 / fps;
                        if t.is_finite() {
                            picker.add(t.clamp(0.0, max_seek), false);
                        }
                    }
                }
            }
        }
        picker.into_frames(next_index)
    }
}

/// The frames of one step that fit in `budget`, in time order: all of them if
/// they fit; else the highest-priority ones (scene cuts by score), or, without
/// priorities, an even spread across the step's frames.
pub(super) fn within_budget(
    fresh: Vec<(f64, Option<f32>)>, budget: usize,
) -> Vec<(f64, Option<f32>)> {
    if fresh.len() <= budget {
        return fresh;
    }
    if budget == 0 {
        return Vec::new();
    }
    if fresh.iter().all(|(_, score)| score.is_some()) {
        let mut idx: Vec<usize> = (0..fresh.len()).collect();
        idx.sort_by(|&a, &b| {
            fresh[b]
                .1
                .partial_cmp(&fresh[a].1)
                .unwrap_or(Ordering::Equal)
                .then(a.cmp(&b))
        });
        idx.truncate(budget);
        idx.sort_unstable();
        idx.into_iter().map(|i| fresh[i]).collect()
    } else {
        let n = fresh.len() as f64;
        (0..budget)
            .map(|i| fresh[((i as f64 + 0.5) * n / budget as f64) as usize])
            .collect()
    }
}

fn cmp_f64(a: &f64, b: &f64) -> Ordering {
    a.partial_cmp(b).unwrap_or(Ordering::Equal)
}
