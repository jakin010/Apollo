use serde::{Deserialize, Serialize};

use super::{Classification, Sample, Segment};

/// An image classifier applied to a video's sampled frames.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Scan {
    /// Rolled up across `samples` via the strategy aggregation (max / mean).
    pub aggregated: Classification,
    /// Where the model's trigger labels fired.
    #[serde(default)]
    pub segments: Vec<Segment>,
    /// Every sample actually classified, in time order.
    #[serde(alias = "frames")]
    pub samples: Vec<Sample>,
}
