//! Building the [`Engine`] from its parts.

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::privacy::SubjectSecret;
use apollo_storage::store::Storage;
use tokio::sync::{Notify, broadcast};

use super::engine::Inner;
use super::{Engine, Lifecycle, Preloads};
use crate::admission::Admission;
use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::judge::SecretWatch;
use crate::live::Live;
use crate::maintenance::{Maintenance, UploadSweep};
use crate::metrics::EngineMetrics;
use crate::models::LabelFetch;
use crate::runner::{JudgeSecret, RunServices};
use crate::scheduler::Scheduler;
use crate::submit::Submit;
use crate::tasks::Tasks;
use crate::uploads::Uploads;
use crate::watch::{BUMP_BUFFER, Bumping};
use crate::webhook::{OutboxDelivery, WebhookSink};
use crate::workers::LoadHook;
use crate::workers::WorkerEnv;

/// What [`Engine::build`] takes beyond [`Engine::with_lifecycle`].
#[derive(Default)]
pub(crate) struct BuildHooks {
    /// Called by the workers before each load.
    pub(crate) load_hook: Option<LoadHook>,
    /// The Hub that labels are downloaded from; huggingface.co when `None`.
    pub(crate) hub_endpoint: Option<String>,
    /// Leaves alone the staged uploads that no task of the store reads.
    pub(crate) own_uploads_only: bool,
}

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
    /// plans don't compile, a model's device or files can't be used, or it
    /// has judges, which need the subject secret of
    /// [`Engine::with_lifecycle`].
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
        Self::with_lifecycle(config, store, webhook, node, lifecycle, None)
    }

    /// [`Engine::with_node`], following the process's `lifecycle`: once it
    /// drains, the engine takes no tasks or webhook deliveries over from
    /// other instances; once it stops, waits end. `secret` keys the hashes of
    /// subjects: judges need it, and take work only while the database
    /// remembers the same one, which the first instance on it stores.
    pub fn with_lifecycle(
        config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String, lifecycle: Lifecycle, secret: Option<SubjectSecret>,
    ) -> Result<Engine, EngineError> {
        let hooks = BuildHooks {
            hub_endpoint: Self::DEFAULT_HUB.map(str::to_string),
            ..Default::default()
        };
        Self::build(config, store, webhook, node, lifecycle, hooks, secret)
    }

    /// [`Engine::new`] for one run of a command on a throwaway `store`. The
    /// upload folder may be that of a running server, whose tasks this store
    /// doesn't know, so their uploads are left alone.
    pub fn for_command(
        config: Arc<Config>, store: Arc<dyn Storage>, secret: Option<SubjectSecret>,
    ) -> Result<Engine, EngineError> {
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let node = uuid::Uuid::new_v4().to_string();
        let hooks = BuildHooks {
            hub_endpoint: Self::DEFAULT_HUB.map(str::to_string),
            own_uploads_only: true,
            ..Default::default()
        };
        let engine = Self::build(config, store, None, node, lifecycle, hooks, secret)?;
        engine.inner.scheduler.take_work();
        Ok(engine)
    }

    /// [`Engine::with_lifecycle`], with `hooks`.
    pub(crate) fn build(
        config: Arc<Config>, store: Arc<dyn Storage>, webhook: Option<Arc<dyn WebhookSink>>,
        node: String, lifecycle: Lifecycle, hooks: BuildHooks, secret: Option<SubjectSecret>,
    ) -> Result<Engine, EngineError> {
        let BuildHooks {
            load_hook,
            hub_endpoint,
            own_uploads_only,
        } = hooks;
        let secret = config
            .require_subject_secret(secret)
            .map_err(|e| EngineError::Config(e.to_string()))?;
        let (device, _) = config.app_device()?;
        tracing::info!(%device, "selected compute device");
        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        let idle_ms = Arc::new(AtomicU64::new(config.idle_ms()));
        let metrics = EngineMetrics::new(lifecycle.clone());
        let preloaded = Arc::new(Notify::new());
        let env = WorkerEnv {
            cache_dir: cache_dir.as_ref(),
            idle_ms: &idle_ms,
            metrics: metrics.counters(),
            preloaded: &preloaded,
            load_hook: load_hook.as_ref(),
        };
        // FINISHED events go through the outbox, to the sink's target.
        let (mut live, _) = Live::build(config, &env, None, 1)?;
        live.webhook_target = webhook.as_ref().map(|sink| sink.target());
        let live = Arc::new(live);
        let config = Arc::clone(&live.config);
        if let Some(warning) = config.cache_outlives_subjects() {
            tracing::warn!("{warning}");
        }

        let (bumps, _) = broadcast::channel(BUMP_BUFFER);
        let store: Arc<dyn Storage> = Arc::new(Bumping::new(store, bumps.clone()));
        let process = uuid::Uuid::new_v4().to_string();
        let lease_ttl = Duration::from_secs(config.database.lease_secs.max(1).into());
        let uploads = Uploads::from_config(&config);
        let mut scheduler = Scheduler::new(
            Arc::clone(&store),
            Arc::clone(&live),
            Admission::default(),
            uploads.dir().to_path_buf(),
            node.as_str(),
            process.as_str(),
            lease_ttl,
        )
        .with_lifecycle(lifecycle.clone())
        // Both are restart-only.
        .with_max_concurrent(config.app.max_concurrent, config.app.max_concurrent_bulk());
        let reloading = Arc::new(tokio::sync::Mutex::new(()));
        let label_fetch = LabelFetch::new(
            scheduler.live_cell(),
            Arc::clone(&reloading),
            cache_dir.clone(),
            hub_endpoint,
            Arc::clone(&preloaded),
        );
        let blocklists = Arc::new(Blocklists::default());
        let secret_watch = secret.as_ref().map(|secret| {
            let every = scheduler.claims().renew_every();
            let id = secret.id().clone();
            Arc::new(SecretWatch::new(id, Arc::clone(&store), &node, every))
        });
        let judge_secret = secret.clone().zip(secret_watch.clone());
        scheduler = scheduler
            .with_services(RunServices::new(
                Arc::clone(&blocklists),
                label_fetch.clone(),
                Arc::clone(metrics.counters()),
            ))
            .with_judge_secret(judge_secret.map(|(secret, watch)| JudgeSecret::new(secret, watch)));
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
        background.push(scheduler.claims().spawn_renewal());
        background.extend(secret_watch.as_ref().map(SecretWatch::spawn));
        let tasks = Tasks::new(Arc::clone(&store), scheduler.clone(), uploads.clone())
            .with_secret(secret.clone(), secret_watch.clone());
        let current = scheduler.clone();
        let maintenance = Maintenance::new(
            Arc::clone(&store),
            move || Arc::clone(&current.live().config),
            UploadSweep::new(uploads.clone(), node.as_str()),
        );
        background.push(maintenance.spawn(own_uploads_only));
        let submit = Submit::new(
            Arc::clone(&store),
            uploads.clone(),
            Arc::clone(scheduler.line_counts()),
            node.clone(),
            process,
            lease_ttl,
            Arc::new(scheduler.clone()),
        )
        .with_judges(secret, secret_watch.clone(), Arc::clone(&blocklists));
        let preloads = Preloads::default();
        preloads.start(&live, &label_fetch);
        let engine = Engine {
            inner: Arc::new(Inner {
                store,
                bumps,
                node,
                lifecycle,
                cache_dir,
                idle_ms,
                metrics,
                preloaded,
                reloading,
                load_hook,
                blocklists,
                secret_watch,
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
