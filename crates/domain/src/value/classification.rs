use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::Aggregation;

use super::{ListMatch, PerceptualHash, Prediction};

/// A set of predictions. The returned set is the top 5 unioned with any label
/// scoring above 0.90 (see [`Classification::from_top`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Classification {
    /// Flat predictions. For a siglip taxonomy model the `label` is the child
    /// category id (the per-parent grouping is left to the caller).
    pub predictions: Vec<Prediction>,
    /// The perceptual hashes of the input, from a `pdq` model with
    /// `emit_hashes`: an image's hash, or a scan's distinct frame hashes (in
    /// its `aggregated` result). Empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hashes: Vec<PerceptualHash>,
    /// From a `pdq` model with `hash_source = "database"`: the version of the
    /// list the input was matched against. A scan's frames each carry the
    /// version they were matched against (a resumed scan may mix versions);
    /// its `aggregated` result carries none. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_version: Option<u64>,
    /// Beside `list_version`: that list's epoch (see `ListHeader::epoch`). A
    /// list deleted and created again can reach the same version with other
    /// entries. `None` also for a result stored before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_epoch: Option<String>,
    /// From a `pdq` model: for each category it matched, the list entry that
    /// matched best (see [`ListMatch`]), by category. A scan's frames each
    /// carry their own (at 0: the frame's time is the sample's); its
    /// `aggregated` result carries each list entry any frame matched once,
    /// with its time. Empty otherwise (and left out when stored).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<ListMatch>,
    /// From a `pdq` model with `hash_source = "database"`, between its worker
    /// and the engine: the image's hashes (its 8 dihedral ones with
    /// `match_rotations`, as the 64-bit words `apollo_inference::PdqHash`
    /// holds), for the engine to match against its copy of the list. Empty
    /// below `min_quality`. Taken out before the result is stored or
    /// returned, and never serialized.
    #[serde(skip)]
    pub match_hashes: Vec<[u64; 4]>,
    /// From a `pdq` model: no usable hash could be made of the input (its
    /// quality is below `min_quality`), so it was matched against nothing.
    /// False otherwise (and left out when stored).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub low_quality: bool,
}

impl Classification {
    /// How many predictions [`Classification::from_top`] returns whatever their
    /// scores.
    pub const TOP_COUNT: usize = 5;

    /// Predictions without hashes.
    pub fn new(predictions: Vec<Prediction>) -> Self {
        Self {
            predictions,
            ..Self::default()
        }
    }

    /// The predictions to return: the top 5 by score, unioned with any label
    /// scoring above 0.90. Input need not be sorted; output is sorted
    /// high-to-low.
    pub fn from_top(mut predictions: Vec<Prediction>) -> Self {
        predictions.sort_by(Prediction::by_score);
        Self::new(
            predictions
                .into_iter()
                .enumerate()
                .filter(|(i, p)| *i < Self::TOP_COUNT || p.score > 0.90)
                .map(|(_, p)| p)
                .collect(),
        )
    }

    /// Roll per-frame classifications into one. Predictions are pooled by `max` or
    /// `mean` of each label's score across all frames (taxonomy child scores pool
    /// the same way, since they are now just flat predictions keyed by child id),
    /// then the standard top-5 ∪ >0.90 selection is applied. `mean` divides by the
    /// total frame count, so a category present in only a few frames pools to a low,
    /// prevalence-weighted score.
    pub fn aggregate(per_frame: &[Self], how: Aggregation) -> Self {
        // Each label's scores across all frames (keeping the name).
        let mut flat: BTreeMap<u32, (&str, Vec<f32>)> = BTreeMap::new();
        for frame in per_frame {
            for p in &frame.predictions {
                let (_, scores) = flat.entry(p.label).or_insert_with(|| (&p.name, Vec::new()));
                scores.push(p.score);
            }
        }

        let predictions = flat
            .into_iter()
            .map(|(label, (name, scores))| {
                Prediction::new(label, name, how.pool(&scores, per_frame.len()))
            })
            .collect::<Vec<_>>();

        // Taxonomy results are flat predictions like any other model now, so there is
        // a single rollup: the standard top-5 ∪ >0.90 selection.
        Self::from_top(predictions)
    }

    /// A frame's score for the trigger labels: the highest of their scores, or 0
    /// when none of them is predicted.
    pub fn trigger_score(&self, labels: &[u32]) -> f32 {
        self.predictions
            .iter()
            .filter(|p| labels.contains(&p.label))
            .map(|p| p.score)
            .fold(0.0, f32::max)
    }

    /// Whether any trigger label is predicted at or above `threshold` — the
    /// early-exit condition for a video scan.
    pub fn triggered(&self, labels: &[u32], threshold: f32) -> bool {
        self.fired(labels, threshold).next().is_some()
    }

    /// The trigger labels predicted at or above `threshold`.
    pub fn triggered_labels(&self, labels: &[u32], threshold: f32) -> BTreeSet<u32> {
        self.fired(labels, threshold).collect()
    }

    fn fired(&self, labels: &[u32], threshold: f32) -> impl Iterator<Item = u32> {
        self.predictions
            .iter()
            .filter(move |p| p.score >= threshold && labels.contains(&p.label))
            .map(|p| p.label)
    }
}
