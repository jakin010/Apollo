use apollo_domain::model::ModelName;
use serde::{Deserialize, Serialize};

/// A result that a source of some kind must have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredResult {
    pub model: ModelName,
    /// The model whose text `model` read; `None` when it read the media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<ModelName>,
}
