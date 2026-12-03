use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use apollo_inference::LoadedModel;

use crate::metrics::ModelMetrics;

/// Builds a model on the worker thread. Errors are reported as text.
pub(crate) type Loader = Box<dyn Fn() -> Result<LoadedModel, String> + Send>;

/// Settings for one worker thread.
pub(crate) struct WorkerSpec {
    /// Thread / log name.
    pub(crate) name: String,
    /// Max images merged into one forward pass.
    pub(crate) batch: usize,
    /// Pin the weights: load at startup and never idle-unload.
    pub(crate) keep_in_memory: bool,
    /// Unload after this many milliseconds without work (unless pinned).
    /// Shared by every worker, so a config reload changes it for all of them.
    pub(crate) idle_ms: Arc<AtomicU64>,
    /// Where the worker counts its loads and batches.
    pub(crate) metrics: Arc<ModelMetrics>,
    /// Woken once a pinned model's first load attempt is over.
    pub(crate) preloaded: Arc<tokio::sync::Notify>,
}

impl WorkerSpec {
    pub(super) fn idle(&self) -> Duration {
        Duration::from_millis(self.idle_ms.load(Ordering::Relaxed).max(1))
    }
}
