//! [`Engine`], the state its handles share, and how it is built.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_storage::{Storage, StorageError};
use tokio::sync::{Semaphore, broadcast};

use super::label_fetch::LabelFetches;
use super::lease::{RunCtl, Takeover};
use super::webhook::MAX_DELIVERING;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::limits::PriorityGate;
use crate::live::{Live, WorkerEnv};
use crate::{Lifecycle, WebhookSink, blocklist, metrics, watch};

/// The orchestration engine. Clone freely — all clones share one core.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
    /// A snapshot this handle is pinned to (see [`Engine::pinned`]); `None`
    /// reads the current one.
    pub(crate) pinned: Option<Arc<Live>>,
    /// The run this handle works for: its claim fences the handle's writes
    /// (see [`Engine::running`]).
    pub(crate) run: Option<Arc<RunCtl>>,
}

pub(crate) struct Inner {
    pub(crate) storage: Arc<dyn Storage>,
    /// `[app].device` resolved at build: every worker opens its own handle of
    /// it (restart-only).
    pub(crate) device: apollo_domain::model::DeviceSpec,
    /// The backend of `device`.
    pub(crate) device_kind: apollo_inference::DeviceKind,
    /// Where model weights are cached (`[app].cache_dir`; restart-only).
    pub(crate) cache_dir: Option<PathBuf>,
    /// Idle-unload timeout in milliseconds, shared with every worker.
    pub(crate) idle_ms: Arc<AtomicU64>,
    /// The reloadable part: config, workers, webhook sink, limits.
    pub(crate) live: RwLock<Arc<Live>>,
    /// This instance's copies of the blocklists in the database, kept across
    /// reloads.
    pub(crate) blocklists: blocklist::Blocklists,
    /// Serializes reloads.
    pub(crate) reloading: tokio::sync::Mutex<()>,
    pub(crate) metrics: metrics::Metrics,
    /// Priority-ordered global ceiling on concurrently processing items
    /// (`[app].max_concurrent`; restart-only).
    pub(crate) gate: Arc<PriorityGate>,
    /// Items currently queued or processing (admission backpressure counter).
    /// Changed only through [`Reservation`](super::Reservation)s.
    pub(crate) in_flight: AtomicUsize,
    /// Of those, how many run each model (by label), for the models'
    /// `max_pending`. Labels with none are absent.
    pub(crate) admitted: Mutex<HashMap<String, usize>>,
    /// The tasks this process runs, by id: each run's claim and its
    /// cooperative cancel signal.
    pub(crate) runs: Mutex<HashMap<String, Arc<RunCtl>>>,
    /// Claims of runs stopped because no renewal was confirmed in time, not
    /// yet handed back: the renewal loop hands them back once the database
    /// answers.
    pub(crate) unreleased: Mutex<Vec<apollo_storage::Held>>,
    /// Upload files in this node's upload directory of tasks this process
    /// stored or read unfinished: those the hourly sweep may remove once no
    /// unfinished task reads them (see [`Engine::sweep_own_uploads`]).
    pub(crate) uploads: Mutex<HashSet<PathBuf>>,
    /// Woken on every cancel, so items waiting for a slot can check theirs.
    pub(crate) cancelled: tokio::sync::Notify,
    /// Woken as a run registers, for the deadline watch.
    pub(crate) registered: tokio::sync::Notify,
    /// This instance's node id, and this process's id (one per start).
    pub(crate) node: String,
    pub(crate) process: String,
    /// Who holds this process's claims: `<node>/<process>`.
    pub(crate) holder: String,
    /// The finished webhooks this process is delivering, by (task, item):
    /// each one's lost flag, set once its delivery claim is found taken.
    pub(crate) deliveries: Mutex<HashMap<(String, usize), Arc<AtomicBool>>>,
    /// Limits how many pending webhooks are redelivered at once.
    pub(crate) redeliveries: Arc<Semaphore>,
    /// How long a claim lasts unless renewed (`[database].lease_secs`).
    pub(crate) lease_ttl: Duration,
    /// Since when the database has answered without a break (for taking over
    /// lapsed leases).
    pub(crate) connected_since: Mutex<Option<Instant>>,
    /// When the database last answered, in milliseconds after `epoch`.
    pub(crate) last_ok: AtomicU64,
    /// When the engine was built.
    pub(crate) epoch: Instant,
    /// Serializes takeover passes, and what they remember between passes.
    pub(crate) takeover: tokio::sync::Mutex<Takeover>,
    /// Shutting down: no new runs, no takeovers.
    pub(crate) closing: AtomicBool,
    /// Woken as `closing` is set, so a takeover pass in progress ends.
    pub(crate) closed: tokio::sync::Notify,
    /// The process's lifecycle: draining stops takeovers, stopping ends
    /// watches.
    pub(crate) lifecycle: Lifecycle,
    /// Woken as each pinned model's worker finishes its first load attempt.
    pub(crate) preloaded: Arc<tokio::sync::Notify>,
    /// Called before each load of a model's weights (tests only).
    pub(crate) load_hook: Option<LoadHook>,
    /// Where the labels of models whose labels come from the repo are
    /// downloaded from instead of huggingface.co (tests only).
    pub(crate) hub_endpoint: Option<String>,
    /// The label downloads running or waiting to retry.
    pub(crate) label_fetches: Mutex<LabelFetches>,
    /// Ids of changed tasks, announced by the storage wrapper.
    pub(crate) changes: broadcast::Sender<Arc<str>>,
    /// One lock per `(owner, request_id)` in use: serializes submissions with
    /// the same key, so two concurrent ones cannot both create a task. Held
    /// until the task is stored, even when the submitting call is dropped
    /// first. Other keys never wait on it.
    pub(crate) idempotency: Mutex<RequestLocks>,
}

/// Called on a model's worker thread, with its label, before each load of
/// its weights. Only tests set one (`testing::engine_with_load_hook`); it
/// may hold the load, as a slow download would.
pub(crate) type LoadHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Locks by `(owner, request_id)`; an entry nobody holds is dropped.
pub(super) type RequestLocks = HashMap<(Option<String>, String), Weak<tokio::sync::Mutex<()>>>;
impl Engine {
    /// A Hub endpoint on a local port nothing can listen on: a label
    /// download through it fails at once and never leaves the machine. Test
    /// engines use it ([`crate::testing::offline_engine`]); tests that serve
    /// labels pass a fake Hub's endpoint to [`Engine::build`] instead.
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) const OFFLINE_HUB: &str = "http://127.0.0.1:0";

    /// Where the public constructors download labels from: huggingface.co,
    /// except in this crate's own tests. Only `cfg(test)` changes it, never a
    /// feature, so no binary built with `test-util` loses its labels.
    #[cfg(test)]
    const DEFAULT_HUB: Option<&str> = Some(Self::OFFLINE_HUB);
    #[cfg(not(test))]
    const DEFAULT_HUB: Option<&str> = None;

    /// Build the engine: select the compute device, spawn one worker per enabled
    /// model, and start the maintenance timer. Fails when the OS refuses a
    /// worker its thread.
    ///
    /// Must be called within a Tokio runtime (it spawns background tasks). Loading
    /// of model weights is lazy — workers load on first use, not here; the
    /// labels of a model whose labels come from its repo are downloaded in
    /// the background, without waiting for them. Its node
    /// id is new each time (see [`Engine::with_node`]).
    pub fn new(
        config: Arc<Config>, storage: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    ) -> Result<Engine, EngineError> {
        Self::with_node(config, storage, webhook, uuid::Uuid::new_v4().to_string())
    }

    /// [`Engine::new`], as node `node`: the name its node-local inputs
    /// (uploads, local files) stay with among instances sharing a database,
    /// the same across restarts. Its lifecycle is serving already.
    pub fn with_node(
        config: Arc<Config>, storage: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String,
    ) -> Result<Engine, EngineError> {
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        Self::with_lifecycle(config, storage, webhook, node, lifecycle)
    }

    /// [`Engine::with_node`], following the process's `lifecycle`: once it
    /// drains, the engine takes no tasks or webhook deliveries over from
    /// other instances; once it stops, watches and waits end.
    pub fn with_lifecycle(
        config: Arc<Config>, storage: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String, lifecycle: Lifecycle,
    ) -> Result<Engine, EngineError> {
        Self::build(
            config,
            storage,
            webhook,
            node,
            lifecycle,
            None,
            Self::DEFAULT_HUB.map(str::to_string),
        )
    }

    /// [`Engine::with_lifecycle`], with a `load_hook` for its workers, and
    /// label downloads from `hub_endpoint` (else huggingface.co).
    pub(crate) fn build(
        config: Arc<Config>, storage: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String, lifecycle: Lifecycle, load_hook: Option<LoadHook>,
        hub_endpoint: Option<String>,
    ) -> Result<Engine, EngineError> {
        // Every enabled model's device is checked before any worker spawns,
        // so a device that can't be used stops startup before a model loads.
        for (label, model) in config.models.iter().filter(|(_, model)| model.enabled) {
            let own = model
                .device()
                .transpose()
                .map_err(|error| EngineError::Config(format!("model '{label}': {error}")))?;
            apollo_inference::DeviceRule::for_architecture(model.architecture)
                .check(label, own, config.app.device)
                .map_err(|error| EngineError::Config(error.to_string()))?;
            if let Some(own) = own {
                tracing::info!(
                    model = %label,
                    device = %own,
                    "checked the model's own device; its worker runs on `[app].device` until \
                     workers open their model's device"
                );
            }
        }
        let (device, device_kind) = config.app_device()?;
        tracing::info!(%device, "selected compute device");

        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        let idle_ms = Arc::new(AtomicU64::new(config.idle_ms()));
        let metrics = metrics::Metrics::new();
        let preloaded = Arc::new(tokio::sync::Notify::new());
        let env = WorkerEnv {
            device,
            device_kind,
            cache_dir: cache_dir.as_ref(),
            idle_ms: &idle_ms,
            metrics: &metrics,
            preloaded: &preloaded,
            load_hook: load_hook.as_ref(),
        };
        let (live, _) = Live::build(config, &env, None, webhook, 1)?;
        let config = &live.config;
        let lease_ttl = Duration::from_secs(config.database.lease_secs.max(1).into());
        let shared = storage.shared();
        let gate = Arc::new(PriorityGate::new(config.app.max_concurrent.max(1) as usize));
        let (changes, _) = broadcast::channel(watch::CHANGE_BUFFER);
        let storage: Arc<dyn Storage> = Arc::new(watch::Notifying {
            inner: storage,
            changes: changes.clone(),
        });

        let process = uuid::Uuid::new_v4().to_string();
        let holder = format!("{node}/{process}");
        let engine = Engine {
            inner: Arc::new(Inner {
                storage,
                device,
                device_kind,
                cache_dir,
                idle_ms,
                live: RwLock::new(Arc::new(live)),
                blocklists: blocklist::Blocklists::default(),
                reloading: tokio::sync::Mutex::new(()),
                metrics,
                gate,
                in_flight: AtomicUsize::new(0),
                admitted: Mutex::new(HashMap::new()),
                runs: Mutex::new(HashMap::new()),
                unreleased: Mutex::new(Vec::new()),
                uploads: Mutex::new(HashSet::new()),
                cancelled: tokio::sync::Notify::new(),
                registered: tokio::sync::Notify::new(),
                changes,
                idempotency: Mutex::new(HashMap::new()),
                node,
                process,
                holder,
                deliveries: Mutex::new(HashMap::new()),
                redeliveries: Arc::new(Semaphore::new(MAX_DELIVERING)),
                lease_ttl,
                connected_since: Mutex::new(Some(Instant::now())),
                last_ok: AtomicU64::new(0),
                epoch: Instant::now(),
                takeover: tokio::sync::Mutex::new(Takeover::default()),
                closing: AtomicBool::new(false),
                closed: tokio::sync::Notify::new(),
                lifecycle,
                preloaded,
                load_hook,
                hub_endpoint,
                label_fetches: Mutex::new(HashMap::new()),
            }),
            pinned: None,
            run: None,
        };
        engine.spawn_maintenance();
        engine.spawn_redelivery();
        engine.spawn_load();
        engine.spawn_blocklist_sync();
        engine.refresh_label_fetches(None);
        if shared {
            engine.spawn_renewal();
            engine.spawn_deadlines();
        }
        Ok(engine)
    }

    /// The live snapshot: the pinned one, or the current one.
    pub(crate) fn live(&self) -> Arc<Live> {
        match &self.pinned {
            Some(live) => Arc::clone(live),
            None => Arc::clone(
                &self
                    .inner
                    .live
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// The config in effect (for this handle).
    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&self.live().config)
    }

    /// The lifecycle the engine follows.
    pub fn lifecycle(&self) -> &Lifecycle {
        &self.inner.lifecycle
    }

    /// Returns once every pinned model (`keep_in_memory`) has made its first
    /// load attempt, whether it loaded or not.
    pub async fn preloads_attempted(&self) {
        wait_preloads(&self.inner.preloaded, || {
            self.inner
                .live
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .registry
                .preloads_attempted()
        })
        .await;
    }

    /// Load `model`'s weights now (downloading them if needed) instead of on
    /// first use. Labels the load took from the model's repo are listed by
    /// the time it returns.
    pub async fn load_model(&self, model: &str) -> Result<(), EngineError> {
        let live = self.live();
        let handle = live
            .registry
            .get(model)
            .ok_or_else(|| EngineError::UnknownModel(model.to_string()))?;
        handle.ensure_loaded().await?;
        if let Some(cfg) = live.config.models.get(model) {
            self.publish_loaded_labels(cfg, &handle).await;
        }
        Ok(())
    }

    /// `work`, a wait for the database on a client's behalf, failing with a
    /// storage timeout once `[database].timeout` passes. Only reads, and waits
    /// for work running in a task of its own, go through here: dropping them
    /// cuts no write short. Background work waits as long as the database takes,
    /// so none of its writes is dropped or overtaken by a later one. Lease
    /// renewals have a limit of their own, from `[database].lease_secs`.
    pub(crate) async fn within<T>(
        &self, work: impl Future<Output = Result<T, EngineError>>,
    ) -> Result<T, EngineError> {
        match self.config().database.timeout {
            0 => work.await,
            secs => {
                let limit = std::time::Duration::from_secs(secs.into());
                tokio::time::timeout(limit, work)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit).into()))
            }
        }
    }

    /// A handle that reads the current snapshot, even from a pinned one.
    pub(crate) fn current(&self) -> Engine {
        Engine {
            inner: Arc::clone(&self.inner),
            pinned: None,
            run: None,
        }
    }

    /// A handle that keeps using the current snapshot even if the config is
    /// reloaded meanwhile, so a task runs start to finish on one config (and
    /// a removed model's worker lives until the tasks using it are done).
    pub(crate) fn pinned(&self) -> Engine {
        Engine {
            inner: Arc::clone(&self.inner),
            pinned: Some(self.live()),
            run: self.run.clone(),
        }
    }
}

/// The result of work spawned as a task of its own.
pub(super) async fn joined<T>(
    task: tokio::task::JoinHandle<Result<T, EngineError>>,
) -> Result<T, EngineError> {
    task.await
        .unwrap_or_else(|e| Err(EngineError::Join(e.to_string())))
}

/// Returns once `attempted` holds, checking it again each time `preloaded` is
/// woken (a pinned model's first load attempt is over).
pub(crate) async fn wait_preloads(preloaded: &tokio::sync::Notify, attempted: impl Fn() -> bool) {
    loop {
        // Registered before the check, so a wake in between isn't missed.
        let woken = preloaded.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if attempted() {
            return;
        }
        woken.await;
    }
}
