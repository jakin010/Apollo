use std::time::SystemTime;

/// A point-in-time view of one worker.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WorkerSnapshot {
    pub(crate) loaded: bool,
    pub(crate) input_size: Option<u32>,
    pub(crate) loads: u64,
    pub(crate) classified: u64,
    pub(crate) last_used: Option<SystemTime>,
    /// Classification / load requests waiting for the worker.
    pub(crate) queued_jobs: usize,
}
