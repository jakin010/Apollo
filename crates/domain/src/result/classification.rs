use serde::{Deserialize, Serialize};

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
        predictions.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Self::new(
            predictions
                .into_iter()
                .enumerate()
                .filter(|(i, p)| *i < 5 || p.score > 0.90)
                .map(|(_, p)| p)
                .collect(),
        )
    }
}
