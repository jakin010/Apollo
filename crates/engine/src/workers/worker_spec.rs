use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use candle_core::Device;

use apollo_domain::model::Architecture;
use apollo_inference::LoadedModel;

use super::ResolvedDevice;
use crate::metrics::ModelMetrics;

/// Builds a model on the worker thread, on the worker's opened device.
/// Errors are reported as text.
pub(crate) type Loader = Box<dyn Fn(&Device) -> Result<LoadedModel, String> + Send>;

/// Settings for one worker thread.
pub(crate) struct WorkerSpec {
    /// Thread / log name, and the model a device error names.
    pub(crate) name: String,
    /// Picks the device table's row the worker opens its device by.
    pub(crate) architecture: Architecture,
    /// The device the worker opens its own handle of.
    pub(crate) device: ResolvedDevice,
    /// Max inputs merged into one forward pass.
    pub(crate) batch: usize,
    /// Pin the weights: never idle-unload.
    pub(crate) keep_in_memory: bool,
    /// Load a pinned model as the worker starts. Off until the new engine
    /// replaces the legacy one, so a pinned model isn't loaded twice.
    pub(crate) preload: bool,
    /// Unload after this many milliseconds without work (unless pinned).
    /// Shared by every worker, so a config reload changes it for all of them.
    pub(crate) idle_ms: Arc<AtomicU64>,
    /// Where the worker counts its loads and batches.
    pub(crate) metrics: Arc<ModelMetrics>,
    /// Woken once a pinned model's first load attempt is over.
    pub(crate) preloaded: Arc<tokio::sync::Notify>,
}

impl WorkerSpec {
    /// Whether the worker loads its model as it starts: a pinned model whose
    /// preload is on.
    pub(super) fn preloads(&self) -> bool {
        self.keep_in_memory && self.preload
    }

    pub(super) fn idle(&self) -> Duration {
        Duration::from_millis(self.idle_ms.load(Ordering::Relaxed).max(1))
    }
}
