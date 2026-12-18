//! The background downloads of the labels of models whose labels come from
//! their repo's `config.json`: one per (repo, revision), retried with backoff.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_config::{Config, LabelMap, ModelConfig};
use apollo_inference::{Hub, LabelDownloadError};
use tokio::task::AbortHandle;

use super::engine::wait_preloads;
use crate::Engine;
use crate::live::{LabelSource, LabelState, Live};
use crate::worker::ModelHandle;

/// A repo and the revision its labels are downloaded at.
pub(crate) type RepoRevision = (String, String);

/// The label downloads running or waiting to retry, by (repo, revision).
pub(crate) type LabelFetches = HashMap<RepoRevision, AbortHandle>;

/// How long a label download may take, and how long it waits to retry.
struct FetchTimes {
    first_retry: Duration,
    max_retry: Duration,
    /// hf-hub sets no request timeout, so a Hub that never answers would
    /// hold the attempt forever without one.
    attempt: Duration,
}

impl FetchTimes {
    const HUB: Self = Self {
        first_retry: Duration::from_secs(60),
        max_retry: Duration::from_secs(3600),
        attempt: Duration::from_secs(30),
    };

    /// Short enough for a test to see a retry and a timeout.
    #[cfg(test)]
    const TEST: Self = Self {
        first_retry: Duration::from_millis(200),
        max_retry: Duration::from_millis(800),
        attempt: Duration::from_secs(2),
    };

    /// The wait after `failures` failed attempts in a row: the first retry's,
    /// doubled after each further failure, at most `max_retry`.
    fn retry_after(&self, failures: u32) -> Duration {
        let factor = 2u32.saturating_pow(failures.saturating_sub(1));
        self.first_retry.saturating_mul(factor).min(self.max_retry)
    }
}

#[cfg(not(test))]
const TIMES: FetchTimes = FetchTimes::HUB;
#[cfg(test)]
const TIMES: FetchTimes = FetchTimes::TEST;

impl Engine {
    /// Start a label download for each (repo, revision) that a model whose
    /// labels come from the repo, and aren't known, needs since `previous`
    /// (`None` at start): the model is new, its labels came from the config
    /// before, or its repo or revision changed. Downloads still needed keep
    /// running; the others are dropped and their results ignored. Also logs
    /// the unused `labels_file` of each new or changed model. Never waits.
    pub(crate) fn refresh_label_fetches(&self, previous: Option<&Config>) {
        let live = self.current().live();
        let mut fetches = self
            .inner
            .label_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut needed = HashSet::new();
        for (label, model) in &live.config.models {
            let old = previous.and_then(|c| c.models.get(label));
            if old != Some(model)
                && model.id2label.is_some()
                && let Some(file) = &model.labels_file
            {
                tracing::info!(
                    model = %label,
                    labels_file = %file,
                    "the model's `labels_file` is unused: its `id2label` is set"
                );
            }
            if LabelSource::of(model) != LabelSource::Repo
                || !matches!(live.labels.get(label), Some(LabelState::NotKnown { .. }))
            {
                continue;
            }
            let key = (model.repo.clone(), model.revision().to_string());
            let changed = old.is_none_or(|old| {
                LabelSource::of(old) != LabelSource::Repo
                    || old.repo != model.repo
                    || old.revision() != model.revision()
            });
            if changed || fetches.contains_key(&key) {
                needed.insert(key);
            }
        }
        fetches.retain(|(repo, revision), fetch| {
            let keep = needed.contains(&(repo.clone(), revision.clone()));
            if !keep {
                fetch.abort();
                tracing::debug!(%repo, %revision, "no model needs the repo's labels any more; their download stopped");
            }
            keep
        });
        if self.inner.closing.load(Ordering::SeqCst) {
            return;
        }
        for key in needed {
            if let std::collections::hash_map::Entry::Vacant(entry) = fetches.entry(key) {
                let task = tokio::spawn(self.current().fetch_labels(entry.key().clone()));
                entry.insert(task.abort_handle());
            }
        }
        drop(fetches);
        self.publish_preloaded_labels(&live);
    }

    /// For each pinned model of `live` still waiting for its repo's labels,
    /// publish the labels of its worker's preload once that has been tried
    /// (see [`Engine::publish_loaded_labels`]). A preload runs on the
    /// worker's thread, with no caller to publish them. Never waits.
    fn publish_preloaded_labels(&self, live: &Live) {
        for (label, model) in &live.config.models {
            if !model.keep_in_memory
                || LabelSource::of(model) != LabelSource::Repo
                || !matches!(live.labels.get(label), Some(LabelState::NotKnown { .. }))
            {
                continue;
            }
            let Some(handle) = live.registry.get(label) else {
                continue;
            };
            let (engine, model) = (self.current(), model.clone());
            tokio::spawn(async move {
                wait_preloads(&engine.inner.preloaded, || handle.preload_attempted()).await;
                engine.publish_loaded_labels(&model, &handle).await;
            });
        }
    }

    /// Make the labels `handle`'s worker loaded `model` with the labels of
    /// every model on its repo and revision that takes them from the repo,
    /// and stop that key's download. Every successful load comes here: one
    /// from `load_model`, a classify's, and a pinned model's preload.
    /// Written into the current snapshot under the reload lock, as a
    /// download's result is. Nothing to do before a load succeeded, for a
    /// model whose labels come from its config, or when no model waits for
    /// them.
    pub(crate) async fn publish_loaded_labels(&self, model: &ModelConfig, handle: &ModelHandle) {
        let Some(labels) = handle.labels() else {
            return;
        };
        if LabelSource::of(model) != LabelSource::Repo {
            return;
        }
        let key = (model.repo.clone(), model.revision().to_string());
        let (repo, revision) = &key;
        if self
            .current()
            .live()
            .labels
            .waiting(repo, revision)
            .is_empty()
        {
            return;
        }
        let _serialized = self.inner.reloading.lock().await;
        let live = self.current().live();
        let models = live.labels.waiting(repo, revision);
        if models.is_empty() {
            return;
        }
        live.labels
            .set_repo_state(repo, revision, &LabelState::Known(labels.to_vec()));
        let fetch = self
            .inner
            .label_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
        if let Some(fetch) = fetch {
            fetch.abort();
        }
        tracing::info!(?models, %repo, %revision, "a model load gave the labels of the models' repo");
    }

    /// Stop every label download and retry, as the engine shuts down.
    pub(crate) fn stop_label_fetches(&self) {
        let mut fetches = self
            .inner
            .label_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, fetch) in fetches.drain() {
            fetch.abort();
        }
    }

    /// Download the labels of `repo` at `revision` until they are known, the
    /// repo's labels are found unusable, no model waits for them, or the
    /// engine closes. Results go into the current snapshot, written under
    /// the reload lock so a reload neither loses nor overtakes them.
    async fn fetch_labels(self, key: RepoRevision) {
        let (repo, revision) = &key;
        let mut failures = 0;
        loop {
            // Registered before the check, so a shutdown in between isn't missed.
            let closed = self.inner.closed.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if self.inner.closing.load(Ordering::SeqCst) {
                return;
            }
            if self.live().labels.waiting(repo, revision).is_empty() {
                let _serialized = self.inner.reloading.lock().await;
                if self.live().labels.waiting(repo, revision).is_empty() {
                    self.end_fetch(&key);
                    return;
                }
            }

            let outcome = self.download_labels(repo, revision).await;

            let _serialized = self.inner.reloading.lock().await;
            if self.inner.closing.load(Ordering::SeqCst) {
                return;
            }
            let live = self.live();
            let models = live.labels.waiting(repo, revision);
            if models.is_empty() {
                self.end_fetch(&key);
                return;
            }
            let reason = match outcome {
                Ok(labels) => {
                    live.labels
                        .set_repo_state(repo, revision, &LabelState::Known(labels.labels()));
                    tracing::info!(?models, %repo, %revision, "downloaded the labels of the models' repo");
                    self.end_fetch(&key);
                    return;
                }
                Err(LabelDownloadError::Labels(reason)) => {
                    tracing::warn!(
                        ?models,
                        %repo,
                        %revision,
                        %reason,
                        "the models' repo has no usable labels; not retried until a model's repo or revision changes"
                    );
                    live.labels
                        .set_repo_state(repo, revision, &LabelState::NotKnown { reason });
                    self.end_fetch(&key);
                    return;
                }
                Err(LabelDownloadError::Fetch(reason)) => reason,
            };
            failures += 1;
            let wait = TIMES.retry_after(failures);
            tracing::warn!(
                ?models,
                %repo,
                %revision,
                %reason,
                retry_in = ?wait,
                "could not download the labels of the models' repo; retrying"
            );
            live.labels
                .set_repo_state(repo, revision, &LabelState::NotKnown { reason });
            drop(_serialized);
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = closed => return,
            }
        }
    }

    /// One attempt at the labels of `repo` at `revision`, on a blocking
    /// thread, failing once it runs past its limit (the thread is left to
    /// end on its own, and its result is ignored).
    async fn download_labels(
        &self, repo: &str, revision: &str,
    ) -> Result<LabelMap, LabelDownloadError> {
        let (repo, revision) = (repo.to_string(), revision.to_string());
        let cache_dir = self.inner.cache_dir.clone();
        let endpoint = self.inner.hub_endpoint.clone();
        let attempt = tokio::task::spawn_blocking(move || {
            Hub::download_labels(&repo, &revision, cache_dir.as_deref(), endpoint.as_deref())
        });
        match tokio::time::timeout(TIMES.attempt, attempt).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => Err(LabelDownloadError::Fetch(format!(
                "config.json: the download stopped ({e})"
            ))),
            Err(_) => Err(LabelDownloadError::Fetch(format!(
                "config.json: no answer within {} seconds",
                TIMES.attempt.as_secs()
            ))),
        }
    }

    /// Forget the download of `key`, which ends.
    fn end_fetch(&self, key: &RepoRevision) {
        self.inner
            .label_fetches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_wait_a_minute_then_double_up_to_an_hour() {
        let minutes: Vec<u64> = (1..=9)
            .map(|failures| FetchTimes::HUB.retry_after(failures).as_secs() / 60)
            .collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(
            FetchTimes::HUB.retry_after(u32::MAX),
            Duration::from_secs(3600)
        );
        assert_eq!(FetchTimes::HUB.attempt, Duration::from_secs(30));
    }
}
