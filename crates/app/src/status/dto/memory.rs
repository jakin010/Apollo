use apollo_engine::dto::engine_status::EngineStatus;
use serde::{Deserialize, Serialize};

use super::Budget;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Memory {
    /// Memory the server process is using: `phys_footprint` on macOS (includes
    /// Metal GPU buffers), resident set size elsewhere. Older servers sent it
    /// as `rss_bytes`.
    #[serde(alias = "rss_bytes")]
    pub used_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
    /// One per memory pool. Empty from older servers.
    #[serde(default)]
    pub budgets: Vec<Budget>,
}

impl From<&EngineStatus> for Memory {
    fn from(status: &EngineStatus) -> Self {
        Self {
            used_bytes: status.memory_bytes,
            limit_bytes: status.max_memory_bytes,
            budgets: status.budgets.iter().cloned().map(Budget::from).collect(),
        }
    }
}
