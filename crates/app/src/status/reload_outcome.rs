use serde::{Deserialize, Serialize};

/// What a reload did (see `apollo_engine::ReloadReport`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReloadOutcome {
    pub generation: u64,
    pub added: Vec<String>,
    pub reloaded: Vec<String>,
    pub kept: Vec<String>,
    pub removed: Vec<String>,
    /// Changed settings that only take effect after a restart.
    pub restart_required: Vec<String>,
    /// What the next start would fail on, from those settings. An older
    /// server sends none.
    #[serde(default)]
    pub warnings: Vec<String>,
}
