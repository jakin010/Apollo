use std::time::SystemTime;

/// One configured model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelStatus {
    pub label: String,
    pub repo: String,
    pub architecture: String,
    /// `false` when the model is disabled in the config (no worker).
    pub enabled: bool,
    /// Weights currently resident.
    pub loaded: bool,
    pub keep_in_memory: bool,
    /// Max images per forward pass.
    pub batch: usize,
    /// Square input side, once the model has been loaded.
    pub input_size: Option<u32>,
    /// Requests waiting for the worker.
    pub queued_jobs: usize,
    /// Inputs accepted and not finished that run this model (what its
    /// `max_pending` is checked against).
    pub admitted: usize,
    /// Times the weights were loaded (idle unloads make this grow).
    pub loads: u64,
    /// Images (and video frames) classified.
    pub classified: u64,
    pub last_used: Option<SystemTime>,
}
