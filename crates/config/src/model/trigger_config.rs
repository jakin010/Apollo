use apollo_policy::ModelTrigger;
use serde::{Deserialize, Serialize};

/// `[models.<label>.trigger]` — what counts as this model firing.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerConfig {
    /// The model fires when any of these category ids scores at or above
    /// `threshold` (a class index for vit; a label index or taxonomy child id
    /// for siglip; a class index for a text model).
    pub labels: Vec<u32>,
    #[serde(default = "crate::config::defaults::trigger_threshold")]
    pub threshold: f32,
}

impl From<TriggerConfig> for ModelTrigger {
    fn from(config: TriggerConfig) -> Self {
        let TriggerConfig { labels, threshold } = config;
        Self { labels, threshold }
    }
}
