use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Model {
    pub label: String,
    pub repo: String,
    pub architecture: String,
    pub enabled: bool,
    pub loaded: bool,
    pub keep_in_memory: bool,
    pub batch: usize,
    pub input_size: Option<u32>,
    pub queued_jobs: usize,
    pub loads: u64,
    pub classified: u64,
    /// Unix seconds.
    pub last_used: Option<u64>,
}
