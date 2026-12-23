use serde::{Deserialize, Serialize};

use super::ProbeRef;

/// One label of a set. Without `evidence`, only an LLM can score it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledLabel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_from: Option<f32>,
    /// The trigger of a label that only an LLM scores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional_threshold: Option<f32>,
    /// In the policy's order, which settles ties.
    pub evidence: Vec<ProbeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<CompiledFloor>,
}

/// The label holds when at least `min_count` fields and parts reach the
/// probe's trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledFloor {
    pub probe: ProbeRef,
    pub min_count: u32,
}
