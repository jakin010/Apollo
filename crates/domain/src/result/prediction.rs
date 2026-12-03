use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// A single (category, score) prediction. `label` is an integer id — a class
/// index (vit), a label-list index (siglip with plain labels), or a taxonomy
/// child-category id (siglip with a taxonomy) — and `name` its readable name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Prediction {
    pub label: u32,
    /// Empty for results stored before names were recorded.
    #[serde(default)]
    pub name: String,
    pub score: f32,
}

impl Prediction {
    pub fn new(label: u32, name: impl Into<String>, score: f32) -> Self {
        Self {
            label,
            name: name.into(),
            score,
        }
    }

    /// Highest score first. A NaN comes before every number, so that cutting
    /// the list short never hides that a model gave one.
    pub fn by_score(&self, other: &Self) -> Ordering {
        match (self.score.is_nan(), other.score.is_nan()) {
            (false, false) => other
                .score
                .partial_cmp(&self.score)
                .unwrap_or(Ordering::Equal),
            (a, b) => b.cmp(&a),
        }
    }
}
