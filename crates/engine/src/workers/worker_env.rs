use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::metrics::Metrics;

/// Called by a worker with its model's label before each load of the
/// model's weights, on the worker's thread; only tests set one.
pub(crate) type LoadHook = Arc<dyn Fn(&str) + Send + Sync>;

/// What a worker is built with besides the model's config.
pub(crate) struct WorkerEnv<'a> {
    pub(crate) cache_dir: Option<&'a PathBuf>,
    /// Idle-unload timeout in milliseconds, shared so a reload changes it for
    /// every worker.
    pub(crate) idle_ms: &'a Arc<AtomicU64>,
    pub(crate) metrics: &'a Metrics,
    /// Woken as a pinned model's worker finishes its first load attempt.
    pub(crate) preloaded: &'a Arc<tokio::sync::Notify>,
    pub(crate) load_hook: Option<&'a LoadHook>,
}
