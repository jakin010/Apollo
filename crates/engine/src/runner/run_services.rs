use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::ModelConfig;
use apollo_domain::cancel::CancelToken;
use apollo_domain::place::Place;

use crate::blocklist::{Blocklists, ListMatcher};
use crate::error::EngineError;
use crate::live::Live;
use crate::metrics::{Metrics, ModelMetrics};
use crate::models::LabelFetch;
use crate::workers::{InputShape, ModelHandle};

/// How long to wait for a cold model to load. Separate from (and much longer
/// than) the model's `timeout`, which only starts once the weights are
/// resident.
pub(super) const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// What the runs on a node share besides their snapshot: the node's copies
/// of the database blocklists, the label downloads a run's model load
/// publishes its labels to, and the node's counters. Cheap to clone. The
/// subject secret isn't here, as only judges need it (see
/// [`JudgeSecret`](super::JudgeSecret)).
#[derive(Clone)]
pub(crate) struct RunServices {
    blocklists: Arc<Blocklists>,
    labels: Option<LabelFetch>,
    metrics: Arc<Metrics>,
}

impl RunServices {
    pub(crate) fn new(
        blocklists: Arc<Blocklists>, labels: LabelFetch, metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            blocklists,
            labels: Some(labels),
            metrics,
        }
    }

    /// The database list `model` (named `label`) matches against, for one
    /// scan or step: it keeps matching against the version taken here (see
    /// [`Blocklists::run_list`]).
    pub(super) fn list_matcher(
        &self, model: &ModelConfig, label: &str,
    ) -> Result<Option<Box<dyn ListMatcher>>, EngineError> {
        let list = self.blocklists.run_list(model, label)?;
        Ok(list.map(|list| Box::new(list) as Box<dyn ListMatcher>))
    }

    /// `label`'s worker in `live` once its weights are loaded (and the repo
    /// labels the load read are published, see [`RunServices::loaded`]), its
    /// input shape, and its config. A cold model may load for up to
    /// [`MODEL_LOAD_TIMEOUT`] before its own `timeout` starts.
    pub(super) async fn load<'l>(
        &self, live: &'l Live, label: &str, cancel: &CancelToken,
    ) -> Result<(Arc<ModelHandle>, InputShape, &'l ModelConfig), EngineError> {
        let (handle, model) = live.worker(label)?;
        match tokio::time::timeout(MODEL_LOAD_TIMEOUT, handle.ensure_loaded(cancel)).await {
            Ok(shape) => {
                let shape = shape?;
                self.loaded(model, &handle).await;
                Ok((handle, shape, model))
            }
            Err(_) => Err(EngineError::load_timed_out(label, MODEL_LOAD_TIMEOUT)),
        }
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

    /// Counts a task whose failure for its end time was written, at `place`
    /// (`apollo_tasks_expired_total`).
    pub(crate) fn task_expired(&self, place: &Place) {
        self.metrics.expired(place);
    }

    #[cfg(test)]
    pub(crate) fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    #[cfg(test)]
    pub(super) fn blocklists(&self) -> &Blocklists {
        &self.blocklists
    }
}

/// No lists loaded, no label downloads, and counters of its own: a scheduler
/// or run without an engine handle.
impl Default for RunServices {
    fn default() -> Self {
        Self {
            blocklists: Arc::new(Blocklists::default()),
            labels: None,
            metrics: Arc::new(Metrics::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field is named with its type, so a new one doesn't compile here
    /// until someone has looked at what it gives every run, on a helper too.
    #[test]
    fn what_a_classify_run_shares_holds_no_secret() {
        let RunServices {
            blocklists,
            labels,
            metrics,
        } = RunServices::default();
        let _: (Arc<Blocklists>, Option<LabelFetch>, Arc<Metrics>) = (blocklists, labels, metrics);
    }
}
