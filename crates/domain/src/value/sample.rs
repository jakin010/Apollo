use serde::{Deserialize, Serialize};

use super::Classification;
use crate::ext::ExactNumber;

/// One classified sample of a scan: a video frame, where `start == end`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Position in processing order.
    pub index: u32,
    /// Seconds into the media.
    #[serde(alias = "timestamp", deserialize_with = "ExactNumber::deserialize")]
    pub start: f64,
    /// Seconds into the media; equal to `start` for a frame (stored frames
    /// from before samples had an end read back as 0 and mean `start`).
    #[serde(default, deserialize_with = "ExactNumber::deserialize")]
    pub end: f64,
    pub classification: Classification,
}

impl Sample {
    /// A video frame at `timestamp`.
    pub fn frame(index: u32, timestamp: f64, classification: Classification) -> Self {
        Self {
            index,
            start: timestamp,
            end: timestamp,
            classification,
        }
    }

    /// The sample's end, never before its start.
    pub fn end(&self) -> f64 {
        self.end.max(self.start)
    }
}
