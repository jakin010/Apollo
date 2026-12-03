use serde::{Deserialize, Serialize};

/// A stretch where a trigger label reached its threshold on consecutive
/// samples (in time order, with no classified sample below it in between).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub label: u32,
    pub name: String,
    /// First and last flagged sample, in seconds.
    pub start: f64,
    pub end: f64,
    /// Highest score in the segment, and where it was.
    pub peak: f32,
    pub peak_at: f64,
    /// Flagged samples in the segment.
    pub samples: u32,
    /// The nearest sample below the threshold on either side (or the media's
    /// start / end): how far the segment may extend.
    pub bound_start: f64,
    pub bound_end: f64,
}
