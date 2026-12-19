use std::time::SystemTime;

use apollo_domain::model::DeviceSpec;

/// One configured model on the new path.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModelStatus {
    pub(crate) label: String,
    /// Empty for a `path` model.
    pub(crate) repo: String,
    /// A `path` model's folder, as configured.
    pub(crate) path: Option<String>,
    pub(crate) architecture: String,
    /// `false` when the model is disabled in the config (no worker).
    pub(crate) enabled: bool,
    /// The device the model's worker opened (`auto` resolved); `None`
    /// without a worker.
    pub(crate) device: Option<DeviceSpec>,
    /// Weights currently resident.
    pub(crate) loaded: bool,
    pub(crate) keep_in_memory: bool,
    /// Max inputs per forward pass.
    pub(crate) batch: usize,
    /// Square input side, once the model has been loaded.
    pub(crate) input_size: Option<u32>,
    /// Requests waiting for the worker.
    pub(crate) queued_jobs: usize,
    /// Tasks in flight that run this model (what its `max_pending` is
    /// checked against).
    pub(crate) admitted: usize,
    /// Times the weights were loaded (idle unloads make this grow).
    pub(crate) loads: u64,
    /// Inputs run.
    pub(crate) classified: u64,
    pub(crate) last_used: Option<SystemTime>,
}
