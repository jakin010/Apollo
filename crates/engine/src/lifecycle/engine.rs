//! [`Engine`]: the new engine's handle, and the state its clones share.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use apollo_config::Config;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

use super::{Lifecycle, Preloads};
use crate::admission::Admission;
use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::judge::SecretWatch;
use crate::live::Live;
use crate::metrics::EngineMetrics;
use crate::models::LabelFetch;
use crate::scheduler::Scheduler;
use crate::submit::Submit;
use crate::tasks::Tasks;
use crate::uploads::Uploads;
use crate::watch::progress_watch::WatchBump;
use crate::webhook::WebhookSink;
use crate::workers::LoadHook;

/// The new engine: submission, the scheduler that runs this node's tasks,
/// the requests on stored tasks, webhooks, maintenance, reload and stop,
/// over the new store and a reloadable [`Live`] snapshot. Cheap to clone;
/// clones share everything. Its background work stops when the last clone
/// is dropped.
#[derive(Clone)]
pub struct Engine {
    pub(super) inner: Arc<Inner>,
}

pub(super) struct Inner {
    /// The store, wrapped to bump the watches on each change.
    pub(super) store: Arc<dyn Storage>,
    pub(super) bumps: broadcast::Sender<WatchBump>,
    /// This instance's node id: the name its staged uploads stay with among
    /// instances sharing a database, the same across restarts.
    pub(super) node: String,
    pub(super) lifecycle: Lifecycle,
    /// Where model weights are cached (`[app].cache_dir`; restart-only).
    pub(super) cache_dir: Option<PathBuf>,
    /// The idle-unload timeout in milliseconds, which a reload changes for
    /// every worker.
    pub(super) idle_ms: Arc<AtomicU64>,
    /// The counters the workers write, and the metrics text.
    pub(super) metrics: EngineMetrics,
    /// Woken as a worker finishes a preload it started itself (the
    /// registry starts none: [`Preloads`] loads the pinned models).
    pub(super) preloaded: Arc<Notify>,
    /// Serializes reloads, and the label downloads' writes with them.
    pub(super) reloading: Arc<tokio::sync::Mutex<()>>,
    /// Called by the workers before each load; only tests set one.
    pub(super) load_hook: Option<LoadHook>,
    pub(super) admission: Admission,
    /// The blocklists' copies, which the metrics report.
    pub(super) blocklists: Arc<Blocklists>,
    /// Kept without judges too: a subject's tasks outlive their judge. `None`
    /// when the engine got no secret.
    pub(super) secret_watch: Option<Arc<SecretWatch>>,
    /// The downloads of the labels of models whose labels come from their
    /// repo.
    pub(super) label_fetch: LabelFetch,
    pub(super) uploads: Uploads,
    /// Runs this node's tasks, and holds the snapshot in force.
    pub(super) scheduler: Scheduler,
    pub(super) submit: Submit,
    pub(super) tasks: Tasks,
    /// Where PROGRESS events go; FINISHED ones go through the outbox.
    pub(super) sink: Option<Arc<dyn WebhookSink>>,
    pub(super) preloads: Preloads,
    /// The renewal, secret, outbox and maintenance loops, aborted at a stop
    /// or when the last clone is dropped, as are the loops recovery starts,
    /// which the scheduler keeps.
    pub(super) background: Mutex<Vec<JoinHandle<()>>>,
}

impl Engine {
    /// The snapshot in force: the config, the workers and the plans.
    pub(crate) fn live(&self) -> Arc<Live> {
        self.inner.scheduler.live()
    }

    /// The config in effect.
    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&self.live().config)
    }

    /// The lifecycle the engine follows.
    pub fn lifecycle(&self) -> &Lifecycle {
        &self.inner.lifecycle
    }

    /// The node id its claims and staged uploads carry.
    pub fn node(&self) -> &str {
        &self.inner.node
    }

    /// Whether the database remembers this instance's subject secret; `None`
    /// for an engine without one.
    pub(crate) fn secret_watch(&self) -> Option<&Arc<SecretWatch>> {
        self.inner.secret_watch.as_ref()
    }

    /// Returns once every pinned model (`keep_in_memory`) has made its first
    /// load attempt, whether it loaded or not.
    pub async fn preloads_attempted(&self) {
        self.inner.preloads.attempted().await;
    }

    /// Loads `model`'s weights now (downloading them if needed) instead of
    /// on first use. Labels the load took from the model's repo are listed
    /// by the time it returns.
    pub async fn load_model(&self, model: &str) -> Result<(), EngineError> {
        let live = self.live();
        let worker = live
            .workers
            .get(model)
            .ok_or_else(|| EngineError::UnknownModel(model.to_string()))?;
        worker
            .ensure_loaded(&apollo_domain::cancel::CancelToken::new())
            .await?;
        if let Some(config) = live.config.models.get(model) {
            self.inner.label_fetch.publish_loaded(config, &worker).await;
        }
        Ok(())
    }

    /// `work`, a wait for the database on a client's behalf, failing with a
    /// storage timeout once `[database].timeout` passes (`0`: no limit).
    pub(super) async fn within<T>(
        &self, work: impl Future<Output = Result<T, EngineError>>,
    ) -> Result<T, EngineError> {
        match self.config().database.timeout {
            0 => work.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, work)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit).into()))
            }
        }
    }

    /// Stops the background loops: renewals, the secret's reads, the
    /// outbox's rounds, maintenance, and the takeover and redelivery recovery
    /// started.
    pub(super) fn stop_background(&self) {
        self.inner.stop_background();
    }

    /// The test reads of this engine's tasks, results and claims.
    #[cfg(test)]
    pub(crate) fn inspect(&self) -> crate::status::Inspect {
        crate::status::Inspect::new(
            Arc::clone(&self.inner.store),
            self.inner.scheduler.clone(),
            self.inner.admission.clone(),
            self.inner.uploads.clone(),
        )
    }
}

impl Inner {
    fn stop_background(&self) {
        let background = std::mem::take(
            &mut *self
                .background
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for task in background {
            task.abort();
        }
        self.scheduler.stop_loops();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop_background();
        self.label_fetch.stop();
    }
}
