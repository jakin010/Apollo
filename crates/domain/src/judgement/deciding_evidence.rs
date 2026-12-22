use serde::{Deserialize, Serialize};

use super::UnitRef;
use crate::model::ModelName;

/// The reading a label's score comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidingEvidence {
    pub unit: UnitRef,
    pub model: ModelName,
    /// The model's label, not the policy's.
    pub label: String,
    /// The scan stopped early, so a later sample could have scored higher.
    pub partial: bool,
}
