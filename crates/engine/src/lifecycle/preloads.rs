//! [`Preloads`]: the pinned models' first loads, which readiness waits for.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use apollo_domain::cancel::CancelToken;
use tokio::sync::watch;

use crate::live::Live;
use crate::models::LabelFetch;

/// The first loads of the pinned models (`keep_in_memory`) on the new
/// workers, started at build and at each reload. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Preloads {
    /// Woken as a load ends and as the pinned models change.
    changed: Arc<watch::Sender<()>>,
    /// How many loads are going on, by model.
    loading: Arc<Mutex<HashMap<String, usize>>>,
    /// The enabled pinned models of the latest snapshot started.
    pinned: Arc<Mutex<HashSet<String>>>,
}

impl Default for Preloads {
    fn default() -> Self {
        Self {
            changed: Arc::new(watch::channel(()).0),
            loading: Arc::default(),
            pinned: Arc::default(),
        }
    }
}

impl Preloads {
    /// Loads each enabled pinned model of `live` in the background. A worker
    /// that is loaded already answers at once. A load that succeeds gives
    /// `labels` the labels it loaded the model with. From now on only
    /// `live`'s pinned models are waited for: a load of a model a reload
    /// unpinned or removed goes on, but no wait waits for it.
    pub(crate) fn start(&self, live: &Live, labels: &LabelFetch) {
        for (label, model) in &live.config.models {
            if !(model.enabled && model.keep_in_memory) {
                continue;
            }
            let Some(worker) = live.workers.get(label) else {
                continue;
            };
            *self.loading().entry(label.clone()).or_default() += 1;
            let preloads = self.clone();
            let (label, model, labels) = (label.clone(), model.clone(), labels.clone());
            tokio::spawn(async move {
                match worker.ensure_loaded(&CancelToken::new()).await {
                    Ok(_) => labels.publish_loaded(&model, &worker).await,
                    Err(e) => {
                        tracing::warn!(model = %label, error = %e, "could not preload a pinned model");
                    }
                }
                preloads.ended(&label);
            });
        }
        // After the loads are counted, so no wait takes a new pinned model
        // for one that has loaded.
        let pinned: HashSet<String> = live
            .config
            .models
            .iter()
            .filter(|(_, model)| model.enabled && model.keep_in_memory)
            .map(|(label, _)| label.clone())
            .collect();
        *self.pinned.lock().unwrap_or_else(PoisonError::into_inner) = pinned;
        self.changed.send_modify(|()| {});
    }

    /// Returns once no model pinned in the latest snapshot started is
    /// loading.
    pub(crate) async fn attempted(&self) {
        let mut changed = self.changed.subscribe();
        // The sender lives as long as `self`, so the wait can't fail.
        let _ = changed.wait_for(|()| !self.loading_pinned()).await;
    }

    /// Whether a load of a model pinned in the latest snapshot is going on.
    fn loading_pinned(&self) -> bool {
        let pinned = self
            .pinned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let loading = self.loading();
        pinned.iter().any(|label| loading.contains_key(label))
    }

    /// Whether a load of `model` started by [`Preloads::start`] is going on.
    pub(crate) fn loading_now(&self, model: &str) -> bool {
        self.loading().contains_key(model)
    }

    fn ended(&self, label: &str) {
        {
            let mut loading = self.loading();
            if let Some(count) = loading.get_mut(label) {
                *count -= 1;
                if *count == 0 {
                    loading.remove(label);
                }
            }
        }
        self.changed.send_modify(|()| {});
    }

    fn loading(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.loading.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
