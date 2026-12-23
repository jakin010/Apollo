use serde::{Deserialize, Serialize};

use super::UnitRef;
use crate::ExactF64;

/// A field or part's place in the order to review the subject in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewEntry {
    pub unit: UnitRef,
    /// The unit has a hit, or a label worth a look. The others follow by age.
    pub ranked: bool,
    pub blocklist_hit: bool,
    pub floor_hit: bool,
    /// Triggered or at their `review_from`, highest first.
    pub labels: Vec<ReviewLabel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection: Option<ReviewLabel>,
}

/// A label's reading on one unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewLabel {
    /// `None` for injection, which is no label of a set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    pub label: String,
    pub score: f32,
    pub triggered: bool,
    /// The scan stopped early, so a later sample could have scored higher.
    pub partial: bool,
    /// For a video, where the score was reached, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
    pub start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
    pub end: Option<f64>,
}
