//! Applying a new config to the running engine.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use apollo_config::Config;

use crate::dto::ReloadReport;
use crate::ext::ConfigExt;
use crate::live::{Live, WorkerEnv};
use crate::{Engine, EngineError, WebhookSink};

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
        let current = Arc::clone(
            &self
                .inner
                .live
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let (config, restart_required) = config.keep_restart_only(&current.config);

        self.inner
            .idle_ms
            .store(config.idle_ms(), Ordering::Relaxed);
        let env = WorkerEnv {
            device: self.inner.device,
            device_kind: self.inner.device_kind,
            cache_dir: self.inner.cache_dir.as_ref(),
            idle_ms: &self.inner.idle_ms,
            metrics: &self.inner.metrics,
            preloaded: &self.inner.preloaded,
            load_hook: self.inner.load_hook.as_ref(),
        };
        let generation = current.generation + 1;
        let (mut live, models) =
            Live::build_off_runtime(Arc::new(config), &env, Some(&current), webhook, generation)
                .await?;
        live.restart_required = restart_required.clone();
        *self
            .inner
            .live
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(live);
        // A pinned model still loading may be gone, or no longer pinned: the
        // readiness wait looks again.
        self.inner.preloaded.notify_waiters();
        // Under the reload lock, which the downloads write their results under.
        self.refresh_label_fetches(Some(&current.config));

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
