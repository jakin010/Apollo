use apollo_engine::dto::budget_status::BudgetStatus;
use serde::{Deserialize, Serialize};

/// One memory pool the models' memory comes from: `unified` on Apple
/// Silicon, `cpu` and `cuda:N` elsewhere.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Budget {
    pub name: String,
    /// `None` when it can't be read.
    pub limit_bytes: Option<u64>,
    pub footprint_bytes: Option<u64>,
    /// The unified budget's Metal part and its `recommendedMaxWorkingSetSize`.
    #[serde(default)]
    pub metal_bytes: Option<u64>,
    #[serde(default)]
    pub metal_limit_bytes: Option<u64>,
    #[serde(default)]
    pub models: Vec<String>,
}

impl From<BudgetStatus> for Budget {
    fn from(status: BudgetStatus) -> Self {
        Self {
            name: status.name,
            limit_bytes: status.limit_bytes,
            footprint_bytes: status.footprint_bytes,
            metal_bytes: status.metal_bytes,
            metal_limit_bytes: status.metal_limit_bytes,
            models: status.models,
        }
    }
}
