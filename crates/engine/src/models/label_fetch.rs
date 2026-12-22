//! [`LabelFetch`]: the background downloads of the labels of models whose
//! labels come from their repo's `config.json`, one per (repo, revision),
//! retried with backoff.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use apollo_config::{Config, LabelMap, ModelConfig};
use apollo_inference::{Hub, LabelDownloadError};
use tokio::sync::Notify;
use tokio::task::AbortHandle;

use crate::live::{LabelSource, LabelState, Live};
use crate::workers::ModelHandle;

/// A repo and the revision its labels are downloaded at.
pub(crate) type RepoRevision = (String, String);

/// The label downloads of the new engine: started, refreshed against the
/// previous config at a reload and stopped at shutdown by the engine handle.
/// Each result goes into the current snapshot, written under the handle's
/// reload lock so a reload neither loses nor overtakes it; known labels
/// reach the snapshot's catalog and judges, which check the `stop_if`s and
/// the policies waiting for them. Cheap to clone.
#[derive(Clone)]
pub(crate) struct LabelFetch {
    inner: Arc<Inner>,
}

struct Inner {
    /// The snapshot in effect, which a reload swaps.
    live: Arc<RwLock<Arc<Live>>>,
    /// The handle's reload lock: held while a reload builds and swaps the
    /// snapshot.
    reloading: Arc<tokio::sync::Mutex<()>>,
    /// Where the Hub caches (`[app].cache_dir`; restart-only).
    cache_dir: Option<PathBuf>,
    /// The Hub to download from; huggingface.co when `None`.
    endpoint: Option<String>,
    /// Woken as a pinned model's worker finishes its first load attempt.
    preloaded: Arc<Notify>,
    /// The downloads running or waiting to retry.
    fetches: Mutex<HashMap<RepoRevision, AbortHandle>>,
    /// The waits for a pinned model's preload, to publish its labels.
    preloads: Mutex<Vec<AbortHandle>>,
    closing: AtomicBool,
    closed: Notify,
}

/// How long a label download may take, and how long it waits to retry.
pub(super) struct FetchTimes {
    first_retry: Duration,
    max_retry: Duration,
    /// hf-hub sets no request timeout, so a Hub that never answers would
    /// hold the attempt forever without one.
    pub(super) attempt: Duration,
}

impl FetchTimes {
    pub(super) const HUB: Self = Self {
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
    pub(super) fn retry_after(&self, failures: u32) -> Duration {
        let factor = 2u32.saturating_pow(failures.saturating_sub(1));
        self.first_retry.saturating_mul(factor).min(self.max_retry)
    }
}

#[cfg(not(test))]
const TIMES: FetchTimes = FetchTimes::HUB;
#[cfg(test)]
const TIMES: FetchTimes = FetchTimes::TEST;

impl LabelFetch {
    /// The downloads for the snapshot in `live`, from the Hub at `endpoint`
    /// (huggingface.co when `None`) into `cache_dir`, serialized with the
    /// reloads that hold `reloading`. `preloaded` is the workers' wake-up as
    /// a pinned model's first load ends. Starts nothing until
    /// [`LabelFetch::refresh`].
    pub(crate) fn new(
        live: Arc<RwLock<Arc<Live>>>, reloading: Arc<tokio::sync::Mutex<()>>,
        cache_dir: Option<PathBuf>, endpoint: Option<String>, preloaded: Arc<Notify>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                live,
                reloading,
                cache_dir,
                endpoint,
                preloaded,
                fetches: Mutex::new(HashMap::new()),
                preloads: Mutex::new(Vec::new()),
                closing: AtomicBool::new(false),
                closed: Notify::new(),
            }),
        }
    }

    /// Start a download for each (repo, revision) that a model whose labels
    /// come from the repo, and aren't known, needs since `previous` (`None`
    /// at start): the model is new, its labels came from elsewhere before,
    /// or its repo or revision changed. Downloads still needed keep running;
    /// the others are aborted and their results ignored. Also logs the
    /// unused `labels_file` of each new or changed model, and publishes the
    /// labels of each pinned model's preload once it has been tried. Called
    /// with the new snapshot in place; never waits. Starts nothing once
    /// stopped.
    pub(crate) fn refresh(&self, previous: Option<&Config>) {
        let live = self.live();
        let mut fetches = self.fetches();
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
                let task = tokio::spawn(self.clone().fetch(entry.key().clone()));
                entry.insert(task.abort_handle());
            }
        }
        drop(fetches);
        self.publish_preloaded(&live);
    }

    /// Make the labels `handle`'s worker loaded `model` with the labels of
    /// every model on its repo and revision that takes them from the repo,
    /// and stop that key's download. Every successful load comes here: a
    /// run's and a pinned model's preload. Written into the current
    /// snapshot under the reload lock, as a download's result is. Nothing to
    /// do before a load succeeded, for a model whose labels come from
    /// elsewhere, or when no model waits for them.
    pub(crate) async fn publish_loaded(&self, model: &ModelConfig, handle: &ModelHandle) {
        let Some(labels) = handle.labels() else {
            return;
        };
        if LabelSource::of(model) != LabelSource::Repo {
            return;
        }
        let key = (model.repo.clone(), model.revision().to_string());
        let (repo, revision) = &key;
        if self.live().labels.waiting(repo, revision).is_empty() {
            return;
        }
        let _serialized = self.inner.reloading.lock().await;
        let live = self.live();
        let models = live.labels.waiting(repo, revision);
        if models.is_empty() {
            return;
        }
        live.labels
            .set_repo_state(repo, revision, &LabelState::Known(labels.to_vec()));
        if let Some(fetch) = self.fetches().remove(&key) {
            fetch.abort();
        }
        tracing::info!(?models, %repo, %revision, "a model load gave the labels of the models' repo");
    }

    /// Abort every download, retry and wait for a preload, as the engine
    /// shuts down. Later refreshes start nothing.
    pub(crate) fn stop(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        self.inner.closed.notify_waiters();
        for (_, fetch) in self.fetches().drain() {
            fetch.abort();
        }
        for wait in self
            .inner
            .preloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            wait.abort();
        }
    }

    /// The (repo, revision) of each download running or waiting to retry,
    /// sorted.
    #[cfg(test)]
    pub(crate) fn fetching(&self) -> Vec<RepoRevision> {
        let mut keys: Vec<_> = self.fetches().keys().cloned().collect();
        keys.sort();
        keys
    }

    /// For each pinned model of `live` still waiting for its repo's labels,
    /// publish the labels of its worker's preload once that has been tried
    /// (see [`LabelFetch::publish_loaded`]). A preload runs on the worker's
    /// thread, with no caller to publish them.
    fn publish_preloaded(&self, live: &Live) {
        let mut preloads = self
            .inner
            .preloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Checked under the lock `stop` drains, so no wait outlives a stop.
        if self.inner.closing.load(Ordering::SeqCst) {
            return;
        }
        preloads.retain(|wait| !wait.is_finished());
        for (label, model) in &live.config.models {
            if !model.keep_in_memory
                || LabelSource::of(model) != LabelSource::Repo
                || !matches!(live.labels.get(label), Some(LabelState::NotKnown { .. }))
            {
                continue;
            }
            let Some(handle) = live.workers.get(label) else {
                continue;
            };
            let (fetch, model) = (self.clone(), model.clone());
            let wait = tokio::spawn(async move {
                fetch.preload_attempted(&handle).await;
                fetch.publish_loaded(&model, &handle).await;
            });
            preloads.push(wait.abort_handle());
        }
    }

    /// Waits until `handle`'s worker has tried its first load.
    async fn preload_attempted(&self, handle: &ModelHandle) {
        loop {
            // Registered before the check, so a wake in between isn't missed.
            let woken = self.inner.preloaded.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if handle.preload_attempted() {
                return;
            }
            woken.await;
        }
    }

    /// Download the labels of `repo` at `revision` until they are known, the
    /// repo's labels are found unusable, no model waits for them, or the
    /// downloads stop.
    async fn fetch(self, key: RepoRevision) {
        let (repo, revision) = &key;
        let mut failures = 0;
        loop {
            // Registered before the check, so a stop in between isn't missed.
            let closed = self.inner.closed.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if self.inner.closing.load(Ordering::SeqCst) {
                return;
            }
            if self.live().labels.waiting(repo, revision).is_empty() {
                let _serialized = self.inner.reloading.lock().await;
                if self.live().labels.waiting(repo, revision).is_empty() {
                    self.end(&key);
                    return;
                }
            }

            let outcome = self.download(repo, revision).await;

            let _serialized = self.inner.reloading.lock().await;
            if self.inner.closing.load(Ordering::SeqCst) {
                return;
            }
            let live = self.live();
            let models = live.labels.waiting(repo, revision);
            if models.is_empty() {
                self.end(&key);
                return;
            }
            let reason = match outcome {
                Ok(labels) => {
                    live.labels
                        .set_repo_state(repo, revision, &LabelState::Known(labels.labels()));
                    tracing::info!(?models, %repo, %revision, "downloaded the labels of the models' repo");
                    self.end(&key);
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
                    self.end(&key);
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
    async fn download(&self, repo: &str, revision: &str) -> Result<LabelMap, LabelDownloadError> {
        let (repo, revision) = (repo.to_string(), revision.to_string());
        let cache_dir = self.inner.cache_dir.clone();
        let endpoint = self.inner.endpoint.clone();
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
    fn end(&self, key: &RepoRevision) {
        self.fetches().remove(key);
    }

    fn live(&self) -> Arc<Live> {
        Arc::clone(
            &self
                .inner
                .live
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn fetches(&self) -> MutexGuard<'_, HashMap<RepoRevision, AbortHandle>> {
        self.inner
            .fetches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
