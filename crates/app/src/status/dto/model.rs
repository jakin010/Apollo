use apollo_domain::SystemTimeExt;
use apollo_engine::dto::model_status::ModelStatus;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Model {
    pub label: String,
    /// Empty for a `path` model.
    pub repo: String,
    /// A `path` model's folder, as configured.
    #[serde(default)]
    pub path: Option<String>,
    pub architecture: String,
    pub enabled: bool,
    /// The device the model's worker opened; `None` without a worker, and
    /// from older servers.
    #[serde(default)]
    pub device: Option<String>,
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
            path: status.path,
            architecture: status.architecture,
            enabled: status.enabled,
            device: status.device.map(|d| d.to_string()),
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
