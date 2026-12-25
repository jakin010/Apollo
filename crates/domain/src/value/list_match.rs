use serde::{Deserialize, Serialize};

use crate::ext::ExactNumber;

/// A list entry a `pdq` model matched: for a category, its entry closest to
/// the input (fewest bits apart; of those, the lowest hash).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListMatch {
    /// The list entry's hash (not the input's): 64 lowercase hex digits.
    pub hash: String,
    /// The entry's category id.
    pub category: u32,
    /// Bits between the entry and the input (the closest of its variants
    /// with `match_rotations`): within the model's `max_distance`.
    pub distance: u32,
    /// For a video, seconds into the media of the first sampled frame that
    /// came this close to the entry; 0 for an image.
    #[serde(default, deserialize_with = "ExactNumber::deserialize")]
    pub at: f64,
}
