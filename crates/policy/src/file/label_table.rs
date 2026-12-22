use apollo_domain::model::ModelName;
use serde::Deserialize;

/// `[[sets.labels]]`: one label of a set. Without `evidence`, only an LLM can
/// score it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelTable {
    pub id: String,
    pub definition: Option<String>,
    pub severity: Option<u32>,
    pub review_from: Option<f32>,
    /// The trigger of a label that only an LLM scores.
    pub provisional_threshold: Option<f32>,
    pub floor: Option<FloorTable>,
    #[serde(default)]
    pub evidence: Vec<EvidenceTable>,
}

/// A model's label that supports the policy's label.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceTable {
    pub model: ModelName,
    pub label: String,
    /// Without it, the model's own trigger.
    pub trigger: Option<f32>,
}

/// The label holds when at least `min_count` fields and parts score
/// `min_score` or more.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorTable {
    pub model: ModelName,
    pub label: String,
    pub min_score: f32,
    #[serde(default = "FloorTable::default_min_count")]
    pub min_count: u32,
}

impl FloorTable {
    fn default_min_count() -> u32 {
        1
    }
}
