use std::time::SystemTime;

use apollo_domain::model::DeviceSpec;

/// One configured model on the new path.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelStatus {
    pub label: String,
    /// Empty for a `path` model.
    pub repo: String,
    /// A `path` model's folder, as configured.
    pub path: Option<String>,
    pub architecture: String,
    /// `false` when the model is disabled in the config (no worker).
    pub enabled: bool,
    /// The device the model's worker opened (`auto` resolved); `None`
    /// without a worker.
    pub device: Option<DeviceSpec>,
    /// Weights currently resident.
    pub loaded: bool,
    pub keep_in_memory: bool,
    /// Max inputs per forward pass.
    pub batch: usize,
    /// Square input side, once the model has been loaded.
    pub input_size: Option<u32>,
    /// Requests waiting for the worker.
    pub queued_jobs: usize,
    /// Interactive tasks in flight that run this model (what its
    /// `max_pending` is checked against).
    pub admitted: usize,
    /// Times the weights were loaded (idle unloads make this grow).
    pub loads: u64,
    /// Inputs run.
    pub classified: u64,
    pub last_used: Option<SystemTime>,
}
