use apollo_engine::dto::engine_status::EngineStatus;
use serde::{Deserialize, Serialize};

/// A plan a failed `stop_if` check disabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct DisabledPlan {
    pub name: String,
    pub reason: String,
}

impl DisabledPlan {
    /// The plans `status` names as disabled, in name order.
    pub(crate) fn all_in(status: &EngineStatus) -> Vec<Self> {
        status
            .disabled_plans
            .iter()
            .map(|(name, reason)| Self {
                name: name.clone(),
                reason: reason.clone(),
            })
            .collect()
    }
}
