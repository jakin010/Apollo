use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::ModelConfig;

use crate::blocklist::{Blocklists, RunList};
use crate::error::EngineError;
use crate::judge::SecretWatch;
use crate::metrics::{Metrics, ModelMetrics};
use crate::models::LabelFetch;
use crate::workers::ModelHandle;

/// What the runs on a node share besides their snapshot: the node's copies
/// of the database blocklists, the label downloads a run's model load
/// publishes its labels to, the node's counters, and whether the database
/// accepts its subject secret. Cheap to clone.
#[derive(Clone)]
pub(crate) struct RunServices {
    blocklists: Arc<Blocklists>,
    labels: Option<LabelFetch>,
    metrics: Arc<Metrics>,
    secret_watch: Option<Arc<SecretWatch>>,
}

impl RunServices {
    pub(crate) fn new(
        blocklists: Arc<Blocklists>, labels: LabelFetch, metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            blocklists,
            labels: Some(labels),
            metrics,
            secret_watch: None,
        }
    }

    /// With the watch on this node's subject secret; `None` when it has none.
    pub(crate) fn with_secret_watch(mut self, secret_watch: Option<Arc<SecretWatch>>) -> Self {
        self.secret_watch = secret_watch;
        self
    }

    /// Whether this node has a subject secret and the database accepts it.
    pub(crate) fn secret_accepted(&self) -> bool {
        let watch = self.secret_watch.as_ref();
        watch.is_some_and(|watch| watch.problem().is_none())
    }

    /// The copy of the database list `model` (named `label`) matches
    /// against, taken once for one run of it (see [`Blocklists::run_list`]).
    pub(super) fn run_list(
        &self, model: &ModelConfig, label: &str,
    ) -> Result<Option<RunList>, EngineError> {
        self.blocklists.run_list(model, label)
    }

    /// Publishes the labels `handle`'s load read for `model`, as every
    /// successful load does (see [`LabelFetch::publish_loaded`]).
    pub(super) async fn loaded(&self, model: &ModelConfig, handle: &ModelHandle) {
        if let Some(labels) = &self.labels {
            labels.publish_loaded(model, handle).await;
        }
    }

    /// Counts `hits` step values taken from the content cache
    /// (`apollo_cache_hits_total`).
    pub(super) fn cache_hits(&self, hits: u64) {
        self.metrics.cache_hits.fetch_add(hits, Ordering::Relaxed);
    }

    /// The counters of model `label`, which its scans count in
    /// (`apollo_scans_total`, `apollo_scan_frames_total`,
    /// `apollo_scan_early_exits_total`).
    pub(super) fn model_metrics(&self, label: &str) -> Arc<ModelMetrics> {
        self.metrics.model(label)
    }

    /// Counts a download of `bytes` that took `took`
    /// (`apollo_fetch_bytes_total`, `apollo_fetch_seconds`).
    pub(super) fn fetched(&self, bytes: u64, took: Duration) {
        self.metrics.fetch_seconds.observe_duration(took);
        self.metrics.fetch_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Counts a part whose content couldn't be fetched
    /// (`apollo_fetch_failures_total`).
    pub(super) fn fetch_failed(&self, transient: bool) {
        self.metrics.fetch_failed(transient);
    }

    #[cfg(test)]
    pub(crate) fn metrics(&self) -> &Metrics {
        &self.metrics
    }
}

/// No lists loaded, no label downloads, no secret, and counters of its own: a
/// scheduler or run without an engine handle.
impl Default for RunServices {
    fn default() -> Self {
        Self {
            blocklists: Arc::new(Blocklists::default()),
            labels: None,
            metrics: Arc::new(Metrics::new()),
            secret_watch: None,
        }
    }
}
