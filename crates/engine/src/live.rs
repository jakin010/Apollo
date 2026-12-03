//! The reloadable part of the engine, and [`Engine::reload`].
//!
//! A reload validates the new config, keeps the model workers whose weights
//! do not depend on anything that changed (see `registry::LoadKey`), and swaps
//! in a new [`Live`] snapshot. Tasks already running keep the snapshot they
//! started with, so they finish on one config, and a removed model's worker
//! exits once they are done. Settings that only take effect at startup are
//! kept at their running values and reported, so the config the engine shows
//! is always the one in effect.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use apollo_config::Config;
use apollo_media::FetchLimits;

use crate::dto::ReloadReport;
use crate::ext::ConfigExt;
use crate::registry::{Registry, WorkerEnv};
use crate::{Engine, EngineError, Overload, WebhookSink};

/// One config and everything derived from it.
pub(crate) struct Live {
    pub(crate) config: Arc<Config>,
    pub(crate) registry: Registry,
    pub(crate) webhook: Option<Arc<dyn WebhookSink>>,
    /// The receiver [`Live::webhook`] delivers to (see [`WebhookSink::target`]).
    pub(crate) webhook_target: Option<String>,
    /// SSRF / resource limits applied to remote input fetches.
    pub(crate) fetch_limits: FetchLimits,
    /// Max decoded pixels (`width * height`) per image; `None` disables the cap.
    pub(crate) max_pixels: Option<u64>,
    /// Soft memory cap in bytes (see [`crate::memory`]); `None` disables it.
    pub(crate) max_memory_bytes: Option<u64>,
    /// Max items queued or in flight before submissions are rejected; `0` = off.
    pub(crate) max_pending: usize,
    /// 1 for the startup config, then one more per reload.
    pub(crate) generation: u64,
    pub(crate) loaded_at: SystemTime,
    /// Settings the last reload kept at their running values until a restart.
    pub(crate) restart_required: Vec<String>,
}

impl Live {
    pub(crate) fn new(
        config: Arc<Config>, registry: Registry, webhook: Option<Arc<dyn WebhookSink>>,
        generation: u64,
    ) -> Self {
        let limits = &config.limits;
        let fetch_limits = FetchLimits {
            allowed_schemes: limits.allowed_schemes.clone(),
            block_private_ips: limits.block_private_ips,
            max_download_bytes: limits.max_download_bytes(),
            connect_timeout: timeout(limits.connect_timeout),
            read_timeout: timeout(limits.read_timeout),
            download_timeout: timeout(limits.download_timeout),
            allow_local_files: limits.allow_local_files,
            local_roots: limits.local_roots.iter().map(PathBuf::from).collect(),
        };
        Self {
            fetch_limits,
            max_pixels: (limits.max_pixels != 0).then_some(limits.max_pixels),
            max_memory_bytes: config.app.max_memory_bytes(),
            max_pending: config.app.max_pending as usize,
            registry,
            webhook_target: webhook.as_ref().map(|s| s.target()),
            webhook,
            generation,
            loaded_at: SystemTime::now(),
            restart_required: Vec::new(),
            config,
        }
    }

    /// Refuse an item when one of its `models` already has its own `max_pending`
    /// items admitted.
    pub(crate) fn check_models(
        &self, admitted: &HashMap<String, usize>, models: &[String],
    ) -> Result<(), EngineError> {
        for label in models {
            let limit = self
                .config
                .models
                .get(label)
                .map_or(0, |m| m.max_pending as usize);
            let n = admitted.get(label).copied().unwrap_or(0);
            if limit > 0 && n >= limit {
                return Err(EngineError::Overloaded {
                    reason: Overload::Model,
                    message: format!("model '{label}' has {n} inputs in flight, limit {limit}"),
                });
            }
        }
        Ok(())
    }
}

/// A timeout setting in seconds; `0` = no limit.
fn timeout(secs: u32) -> Option<Duration> {
    (secs != 0).then(|| Duration::from_secs(secs.into()))
}

impl Engine {
    /// Apply `config` (with `webhook`, the sink built for its `[webhook]`
    /// section) to the running engine. The config is validated first; an
    /// invalid one is rejected and the running config stays. Reloads are
    /// serialized.
    pub async fn reload(
        &self, config: Config, webhook: Option<Arc<dyn WebhookSink>>,
    ) -> Result<ReloadReport, EngineError> {
        config
            .validate()
            .map_err(|e| EngineError::Config(e.to_string()))?;
        if !config.has_models() {
            return Err(EngineError::Config(
                "no models configured — nothing to serve".into(),
            ));
        }
        let _serialized = self.inner.reloading.lock().await;
        let current = Arc::clone(&self.inner.live.read().expect("live lock poisoned"));
        let (config, restart_required) = config.keep_restart_only(&current.config);

        self.inner
            .idle_ms
            .store(config.idle_ms(), Ordering::Relaxed);
        let env = WorkerEnv {
            kind: self.inner.device,
            cache_dir: self.inner.cache_dir.as_ref(),
            idle_ms: &self.inner.idle_ms,
            metrics: &self.inner.metrics,
            preloaded: &self.inner.preloaded,
            load_hook: self.inner.load_hook.as_ref(),
        };
        let (registry, models) = Registry::build(&config, &env, Some(&current.registry));
        let generation = current.generation + 1;
        let mut live = Live::new(Arc::new(config), registry, webhook, generation);
        live.restart_required = restart_required.clone();
        *self.inner.live.write().expect("live lock poisoned") = Arc::new(live);
        // A pinned model still loading may be gone, or no longer pinned: the
        // readiness wait looks again.
        self.inner.preloaded.notify_waiters();

        tracing::info!(
            generation,
            added = ?models.added,
            reloaded = ?models.reloaded,
            removed = ?models.removed,
            "config reloaded"
        );
        if !restart_required.is_empty() {
            tracing::warn!(
                settings = ?restart_required,
                "changed settings take effect after a restart"
            );
        }
        Ok(ReloadReport {
            generation,
            models,
            restart_required,
        })
    }

    /// The running config's generation and when it was applied.
    pub fn config_generation(&self) -> (u64, SystemTime) {
        let live = self.live();
        (live.generation, live.loaded_at)
    }
}
