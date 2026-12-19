use apollo_domain::SystemTimeExt;
use apollo_engine::dto::model_status::ModelStatus;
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

impl From<ModelStatus> for Model {
    fn from(status: ModelStatus) -> Self {
        Self {
            label: status.label,
            repo: status.repo,
            architecture: status.architecture,
            enabled: status.enabled,
            loaded: status.loaded,
            keep_in_memory: status.keep_in_memory,
            batch: status.batch,
            input_size: status.input_size,
            queued_jobs: status.queued_jobs,
            loads: status.loads,
            classified: status.classified,
            last_used: status.last_used.map(|at| at.unix_secs() as u64),
        }
    }
}
