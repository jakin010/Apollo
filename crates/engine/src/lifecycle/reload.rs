//! Applying a new config to the running [`Engine`].

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use apollo_config::Config;

use super::Engine;
use crate::dto::ReloadReport;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::live::{Live, WorkerEnv};

impl Engine {
    /// Applies `config` to the running engine. The config is validated
    /// first; an invalid one, or one whose plans or models can't be used, is
    /// refused and the running config stays. Restart-only settings keep
    /// their running values and are reported, `[webhook]` among them (the
    /// sink the engine was built with keeps delivering). Tasks running keep
    /// the snapshot they started with. The label downloads follow the new
    /// models. Reloads are serialized.
    pub async fn reload(&self, config: Config) -> Result<ReloadReport, EngineError> {
        config
            .validate()
            .map_err(|e| EngineError::Config(e.to_string()))?;
        if !config.has_models() {
            return Err(EngineError::Config(
                "no models configured — nothing to serve".into(),
            ));
        }
        let inner = &self.inner;
        let _serialized = inner.reloading.lock().await;
        let current = self.live();
        let (mut config, mut restart_required) = config.keep_restart_only(&current.config);
        if config.webhook != current.config.webhook {
            restart_required.push("webhook".to_string());
            config.webhook = current.config.webhook.clone();
        }

        let idle_ms = config.idle_ms();
        let env = WorkerEnv {
            device: inner.device,
            device_kind: inner.device_kind,
            cache_dir: inner.cache_dir.as_ref(),
            idle_ms: &inner.idle_ms,
            metrics: inner.metrics.counters(),
            preloaded: &inner.preloaded,
            load_hook: inner.load_hook.as_ref(),
        };
        let generation = current.generation + 1;
        let (mut live, models) =
            Live::build_off_runtime(Arc::new(config), &env, Some(&current), None, generation)
                .await?;
        live.webhook_target = current.webhook_target.clone();
        live.restart_required = restart_required.clone();
        let live = Arc::new(live);
        // Only now: the running workers read it, and a refused config
        // changes nothing.
        inner.idle_ms.store(idle_ms, Ordering::Relaxed);
        // Started first, so a load sample never finds a new pinned model
        // neither loaded nor loading.
        inner.preloads.start(&live, &inner.label_fetch);
        inner.scheduler.set_live(Arc::clone(&live));
        inner.label_fetch.refresh(Some(&current.config));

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
