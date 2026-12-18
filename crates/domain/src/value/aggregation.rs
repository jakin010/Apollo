//! [`Aggregation`]: how several scores become one.

use serde::{Deserialize, Serialize};

/// Aggregation across classified frames, or across a taxonomy category's
/// prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Aggregation {
    Max,
    #[serde(alias = "average")]
    Mean,
}

impl Aggregation {
    /// Pool `scores` into one. `Mean` divides by `count`, which may be more
    /// than the number of scores: the missing ones count as 0.
    pub fn pool(self, scores: &[f32], count: usize) -> f32 {
        match self {
            Self::Max => scores.iter().copied().fold(f32::MIN, f32::max),
            Self::Mean => scores.iter().copied().fold(0.0, |a, b| a + b) / count as f32,
        }
    }
}
