use apollo_domain::model::ModelName;
use serde::Deserialize;

/// `[injection]`: the classifier that finds text written to steer a model.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InjectionTable {
    pub model: ModelName,
    pub label: String,
    pub severity: u32,
    pub review_from: f32,
    /// Without it, the model's own trigger.
    pub trigger: Option<f32>,
}
