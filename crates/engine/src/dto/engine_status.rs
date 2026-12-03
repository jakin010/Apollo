use super::{BlocklistStatus, ModelStatus, StoredCounts};

/// Live engine state.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineStatus {
    /// Compute backend the model workers use (`cuda`, `metal`, `cpu`).
    pub device: String,
    /// Items accepted and not yet finished (queued, fetching, or running).
    pub items_in_flight: usize,
    /// Backpressure limit on `items_in_flight` (`0` = unlimited).
    pub max_pending: usize,
    /// Concurrency slots (`[app].max_concurrent`).
    pub slots_total: usize,
    /// Slots held by items being processed.
    pub slots_busy: usize,
    /// Items waiting for a slot.
    pub slots_waiting: usize,
    /// Memory the process is using (`phys_footprint` on macOS, which includes
    /// Metal buffers; resident set size elsewhere), when the platform reports it.
    pub memory_bytes: Option<u64>,
    /// Soft memory cap (`[app].max_memory`), when set.
    pub max_memory_bytes: Option<u64>,
    pub models: Vec<ModelStatus>,
    /// The blocklists in the database the models match against.
    pub blocklists: Vec<BlocklistStatus>,
    /// What was read from the database; `None` when it failed or did not
    /// answer in time.
    pub stored: Option<StoredCounts>,
}
