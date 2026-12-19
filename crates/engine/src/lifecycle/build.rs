//! Building the [`Engine`] from its parts.

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_config::Config;
use apollo_storage::store::Storage;
use tokio::sync::{Notify, broadcast};

use super::engine::Inner;
use super::{Engine, Lifecycle, Preloads};
use crate::LoadHook;
use crate::admission::Admission;
use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::live::{Live, WorkerEnv};
use crate::maintenance::{Maintenance, UploadSweep};
use crate::metrics::EngineMetrics;
use crate::models::LabelFetch;
use crate::runner::RunServices;
use crate::scheduler::Scheduler;
use crate::submit::Submit;
use crate::tasks::Tasks;
use crate::uploads::Uploads;
use crate::watch::{BUMP_BUFFER, Bumping};
use crate::webhook::{OutboxDelivery, WebhookSink};

impl Engine {
    /// A Hub endpoint on a local port nothing can listen on: a label
    /// download through it fails at once and never leaves the machine.
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) const OFFLINE_HUB: &str = "http://127.0.0.1:0";

    /// Where the public constructors download labels from: huggingface.co,
    /// except in this crate's own tests. Only `cfg(test)` changes it, never a
    /// feature, so no binary built with `test-util` loses its labels.
    #[cfg(test)]
    const DEFAULT_HUB: Option<&str> = Some(Self::OFFLINE_HUB);
    #[cfg(not(test))]
    const DEFAULT_HUB: Option<&str> = None;

    /// Builds the engine on `store` (opened and migrated): a worker per
    /// enabled model, each on its own device, the scheduler that runs this
    /// node's tasks and renews their claims, FINISHED webhooks delivered
    /// from the outbox to `webhook` when given, and the hourly maintenance;
    /// pinned models start loading, the labels of models whose labels come
    /// from their repo start downloading, and the load sampler publishes a
    /// sample into the lifecycle now and every second; the blocklists'
    /// copies sync every `[blocklist].poll_secs` (load them with
    /// [`Engine::load_blocklists`]). Its node id is new each time (see
    /// [`Engine::with_node`]); call [`Engine::recover`] once before serving.
    ///
    /// Must be called within a Tokio runtime. Fails when the config's
    /// plans don't compile, or a model's device or files can't be used.
    pub fn new(
        config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
    ) -> Result<Engine, EngineError> {
        Self::with_node(config, store, webhook, uuid::Uuid::new_v4().to_string())
    }

    /// [`Engine::new`], as node `node`, the same across restarts. Its
    /// lifecycle is serving already.
    pub fn with_node(
        config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String,
    ) -> Result<Engine, EngineError> {
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        Self::with_lifecycle(config, store, webhook, node, lifecycle)
    }

    /// [`Engine::with_node`], following the process's `lifecycle`: once it
    /// drains, the engine takes no tasks or webhook deliveries over from
    /// other instances; once it stops, waits end.
    pub fn with_lifecycle(
        config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String, lifecycle: Lifecycle,
    ) -> Result<Engine, EngineError> {
        Self::build(
            config,
            store,
            webhook,
            node,
            lifecycle,
            None,
            Self::DEFAULT_HUB.map(str::to_string),
        )
    }

    /// [`Engine::with_lifecycle`], its workers calling `load_hook` before
    /// each load, downloading labels from the Hub at `hub_endpoint`
    /// (huggingface.co when `None`).
    pub(crate) fn build(
        config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String, lifecycle: Lifecycle, load_hook: Option<LoadHook>,
        hub_endpoint: Option<String>,
    ) -> Result<Engine, EngineError> {
        let (device, device_kind) = config.app_device()?;
        tracing::info!(%device, "selected compute device");
        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        let idle_ms = Arc::new(AtomicU64::new(config.idle_ms()));
        let metrics = EngineMetrics::new(lifecycle.clone());
        let preloaded = Arc::new(Notify::new());
        let env = WorkerEnv {
            device,
            device_kind,
            cache_dir: cache_dir.as_ref(),
            idle_ms: &idle_ms,
            metrics: metrics.counters(),
            preloaded: &preloaded,
            load_hook: load_hook.as_ref(),
        };
        // `Live` still takes the legacy sink; the new path delivers through
        // the outbox, to the new sink's target.
        let (mut live, _) = Live::build(config, &env, None, None, 1)?;
        live.webhook_target = webhook.as_ref().map(|sink| sink.target());
        let live = Arc::new(live);
        let config = Arc::clone(&live.config);

        let (bumps, _) = broadcast::channel(BUMP_BUFFER);
        let store: Arc<dyn Storage> = Arc::new(Bumping::new(store, bumps.clone()));
        let process = uuid::Uuid::new_v4().to_string();
        let lease_ttl = Duration::from_secs(config.database.lease_secs.max(1).into());
        let admission = Admission::default();
        let uploads = Uploads::from_config(&config);
        let mut scheduler = Scheduler::new(
            Arc::clone(&store),
            Arc::clone(&live),
            admission.clone(),
            uploads.dir().to_path_buf(),
            node.as_str(),
            process.as_str(),
            lease_ttl,
        )
        .with_lifecycle(lifecycle.clone());
        let reloading = Arc::new(tokio::sync::Mutex::new(()));
        let label_fetch = LabelFetch::new(
            scheduler.live_cell(),
            Arc::clone(&reloading),
            cache_dir.clone(),
            hub_endpoint,
            Arc::clone(&preloaded),
        );
        let blocklists = Arc::new(Blocklists::default());
        scheduler = scheduler.with_services(RunServices::new(
            Arc::clone(&blocklists),
            label_fetch.clone(),
            Arc::clone(metrics.counters()),
        ));
        let mut background = Vec::new();
        if let Some(sink) = &webhook {
            let outbox = OutboxDelivery::new(
                Arc::clone(&store),
                Arc::clone(sink),
                scheduler.holder(),
                lease_ttl,
                lifecycle.clone(),
                scheduler.contact(),
                Arc::clone(metrics.counters()),
            );
            // Without a `[webhook]` table only the claims are renewed.
            let every = config.webhook.as_ref().map_or(Duration::ZERO, |webhook| {
                Duration::from_secs(webhook.redelivery_secs.into())
            });
            background.push(outbox.spawn(every));
            scheduler = scheduler.with_outbox(outbox);
        }
        background.push(scheduler.spawn_renewal());
        let tasks = Tasks::new(Arc::clone(&store), scheduler.clone(), uploads.clone());
        let current = scheduler.clone();
        let maintenance = Maintenance::new(
            Arc::clone(&store),
            move || Arc::clone(&current.live().config),
            UploadSweep::new(uploads.clone()),
        );
        background.push(maintenance.spawn());
        let submit = Submit::new(
            Arc::clone(&store),
            uploads.clone(),
            admission.clone(),
            node.clone(),
            process,
            lease_ttl,
            Arc::new(scheduler.clone()),
        );
        let preloads = Preloads::default();
        preloads.start(&live, &label_fetch);
        let engine = Engine {
            inner: Arc::new(Inner {
                store,
                bumps,
                node,
                lifecycle,
                device,
                device_kind,
                cache_dir,
                idle_ms,
                metrics,
                preloaded,
                reloading,
                load_hook,
                admission,
                blocklists,
                label_fetch,
                uploads,
                scheduler,
                submit,
                tasks,
                sink: webhook,
                preloads,
                background: Mutex::new(background),
            }),
        };
        engine.spawn_load();
        engine.spawn_blocklist_sync();
        engine.inner.label_fetch.refresh(None);
        Ok(engine)
    }
}
