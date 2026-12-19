//! [`Preloads`]: the pinned models' first loads, which readiness waits for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use apollo_domain::cancel::CancelToken;
use tokio::sync::watch;

use crate::live::Live;
use crate::models::LabelFetch;

/// The first loads of the pinned models (`keep_in_memory`) on the new
/// workers, started at build and at each reload. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Preloads {
    /// How many loads are going on.
    pending: Arc<watch::Sender<usize>>,
    /// How many loads are going on, by model.
    loading: Arc<Mutex<HashMap<String, usize>>>,
}

impl Default for Preloads {
    fn default() -> Self {
        Self {
            pending: Arc::new(watch::channel(0).0),
            loading: Arc::default(),
        }
    }
}

impl Preloads {
    /// Loads each enabled pinned model of `live` in the background. A worker
    /// that is loaded already answers at once. A load that succeeds gives
    /// `labels` the labels it loaded the model with.
    pub(crate) fn start(&self, live: &Live, labels: &LabelFetch) {
        for (label, model) in &live.config.models {
            if !(model.enabled && model.keep_in_memory) {
                continue;
            }
            let Some(worker) = live.workers.get(label) else {
                continue;
            };
            self.pending.send_modify(|pending| *pending += 1);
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
    }

    /// Returns once no load started by [`Preloads::start`] is going on.
    pub(crate) async fn attempted(&self) {
        let mut pending = self.pending.subscribe();
        // The sender lives as long as `self`, so the wait can't fail.
        let _ = pending.wait_for(|pending| *pending == 0).await;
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
        self.pending.send_modify(|pending| *pending -= 1);
    }

    fn loading(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.loading.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
