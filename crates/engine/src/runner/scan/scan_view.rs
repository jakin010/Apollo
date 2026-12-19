use std::collections::BTreeMap;

use apollo_config::{StrategyConfig, TriggerConfig};
use apollo_domain::value::{
    Aggregation, Classification, ListMatch, PerceptualHash, Sample, Scan, Segment,
};
use apollo_inference::PdqHash;
use apollo_media::Confirm;

/// How a scan's samples roll up: the aggregation and confirmation rule of
/// the view it was scanned under, and the media's length (the last
/// segment's outer bound).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ScanView {
    pub(crate) aggregation: Aggregation,
    pub(crate) rule: Option<Confirm>,
    pub(crate) duration: f64,
}

impl ScanView {
    /// A frame scan under `strategy` of media `duration` seconds long.
    pub(crate) fn frames(strategy: &StrategyConfig, duration: f64) -> Self {
        Self {
            aggregation: strategy.aggregation,
            rule: Confirm::from_strategy(strategy),
            duration,
        }
    }

    /// A scan of timed text segments: each label's highest score, with no
    /// confirmation.
    pub(crate) fn segments(duration: f64) -> Self {
        Self {
            aggregation: Aggregation::Max,
            rule: None,
            duration,
        }
    }
}

pub(crate) trait ScanAssembly {
    /// A [`Scan`] of classified `samples` under `view`, at the threshold
    /// `trigger` (the model's ThresholdSet value; in M1 the config's
    /// `trigger`, version 0): the samples ordered by time, rolled up by the
    /// view's aggregation ([`Classification::aggregate`]), and the
    /// [`Segment`]s where a trigger label reached its threshold. A trigger
    /// without labels flags nothing. The samples' perceptual hashes (`pdq`
    /// with `emit_hashes`) go to the aggregated result, near-repeats left
    /// out, and so do the list entries they matched, each once.
    ///
    /// With the view's confirmation rule, an unconfirmed sample's
    /// trigger-label scores count as its surroundings in the roll-up and the
    /// segments ([`Confirm::confirmed_scores`]), so a lone spike cannot flag
    /// the video; the per-sample results stay as classified.
    fn assemble(samples: Vec<Sample>, view: &ScanView, trigger: Option<&TriggerConfig>) -> Self;
}

impl ScanAssembly for Scan {
    fn assemble(
        mut samples: Vec<Sample>, view: &ScanView, trigger: Option<&TriggerConfig>,
    ) -> Self {
        samples.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.index.cmp(&b.index)));
        let mut effective: Vec<Classification> =
            samples.iter().map(|s| s.classification.clone()).collect();
        let mut segments = Vec::new();
        if let Some(TriggerConfig { labels, threshold }) =
            trigger.filter(|trigger| !trigger.labels.is_empty())
        {
            if let Some(rule) = view.rule {
                let scored: Vec<(f64, f32)> = samples
                    .iter()
                    .map(|s| (s.start, s.classification.trigger_score(labels)))
                    .collect();
                let confirmed = rule.confirmed_scores(&scored, *threshold);
                for ((class, (_, raw)), cap) in effective.iter_mut().zip(&scored).zip(confirmed) {
                    if cap < *raw {
                        for p in &mut class.predictions {
                            if labels.contains(&p.label) {
                                p.score = p.score.min(cap);
                            }
                        }
                    }
                }
            }
            segments = find_segments(&samples, &effective, labels, *threshold, view.duration);
        }
        let mut aggregated = Classification::aggregate(&effective, view.aggregation);
        aggregated.hashes = distinct_hashes(&samples);
        aggregated.matches = scan_matches(&samples);
        Self {
            aggregated,
            segments,
            samples,
        }
    }
}

/// A frame hash within this many bits of the last one kept is the same shot:
/// left out of a scan's hashes.
const REPEAT_DISTANCE: u32 = 8;

/// The samples' hashes in time order, each with its sample's time, leaving
/// out one within [`REPEAT_DISTANCE`] of the last hash kept (a still or slowly
/// moving shot). Samples without a hash (low quality, or another model) are
/// passed over, so a blank frame between two of the same shot doesn't repeat
/// it. A hash that does not parse is kept and never compared.
fn distinct_hashes(samples: &[Sample]) -> Vec<PerceptualHash> {
    let mut out = Vec::new();
    let mut last: Option<PdqHash> = None;
    for sample in samples {
        for h in &sample.classification.hashes {
            let parsed = h.hash.parse::<PdqHash>().ok();
            if let (Some(a), Some(b)) = (parsed, last)
                && a.distance(&b) <= REPEAT_DISTANCE
            {
                continue;
            }
            if parsed.is_some() {
                last = parsed;
            }
            out.push(PerceptualHash {
                at: sample.start,
                ..h.clone()
            });
        }
    }
    out
}

/// The list entries the time-ordered `samples` matched (`pdq`): each entry
/// (by category and hash) once, with the smallest distance a sample came to
/// it and the time of the first sample that came that close. Ordered by
/// category, then distance, then hash.
fn scan_matches(samples: &[Sample]) -> Vec<ListMatch> {
    let mut best: BTreeMap<(u32, &str), ListMatch> = BTreeMap::new();
    for sample in samples {
        for m in &sample.classification.matches {
            let found = ListMatch {
                at: sample.start,
                ..m.clone()
            };
            best.entry((m.category, m.hash.as_str()))
                .and_modify(|kept| {
                    if found.distance < kept.distance {
                        *kept = found.clone();
                    }
                })
                .or_insert(found);
        }
    }
    let mut out: Vec<ListMatch> = best.into_values().collect();
    out.sort_by(|a, b| (a.category, a.distance, &a.hash).cmp(&(b.category, b.distance, &b.hash)));
    out
}

/// Per trigger label, merge time-adjacent samples scoring at or above
/// `threshold` (by `scores`, parallel to the time-ordered `samples`) into
/// segments. A segment's bounds are the nearest sample below the threshold on
/// either side, or the media's edges. Ordered by start, then label.
fn find_segments(
    samples: &[Sample], scores: &[Classification], labels: &[u32], threshold: f32, duration: f64,
) -> Vec<Segment> {
    let mut out = Vec::new();
    for &label in labels {
        let mut open: Option<Segment> = None;
        // End of the last sample below the threshold: the next segment's bound.
        let mut last_clear = 0.0;
        for (sample, class) in samples.iter().zip(scores) {
            let flagged = class
                .predictions
                .iter()
                .find(|p| p.label == label && p.score >= threshold);
            match flagged {
                Some(p) => {
                    let seg = open.get_or_insert_with(|| Segment {
                        label,
                        name: p.name.clone(),
                        start: sample.start,
                        end: sample.end(),
                        peak: f32::MIN,
                        peak_at: sample.start,
                        samples: 0,
                        bound_start: last_clear,
                        bound_end: duration,
                    });
                    seg.end = sample.end();
                    seg.samples += 1;
                    if p.score > seg.peak {
                        seg.peak = p.score;
                        seg.peak_at = sample.start;
                    }
                }
                None => {
                    if let Some(mut seg) = open.take() {
                        seg.bound_end = sample.start;
                        out.push(seg);
                    }
                    last_clear = sample.end();
                }
            }
        }
        if let Some(mut seg) = open {
            seg.bound_end = seg.bound_end.max(seg.end);
            out.push(seg);
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.label.cmp(&b.label)));
    out
}
