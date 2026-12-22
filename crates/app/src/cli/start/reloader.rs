use apollo_config::{Config, ConfigError};
use apollo_engine::lifecycle::Engine;
use apollo_server::ScopeSubjects;
use tokio::sync::watch;

use super::{ConfigSource, LogFilter};
use crate::ext::{ConfigExt, MetricsConfigExt};
use crate::monitoring::allow::{Bound, Published};
use crate::status::ReloadOutcome;

/// Re-reads the config and applies it to the running server (`apollo reload`,
/// SIGHUP).
#[derive(Clone)]
pub(super) struct Reloader {
    pub(super) engine: Engine,
    pub(super) source: ConfigSource,
    pub(super) log_filter: Option<LogFilter>,
    /// The allow lists the listeners check.
    pub(super) published: watch::Sender<Published>,
    /// The `/metrics` listener's socket, when it runs.
    pub(super) metrics: Option<Bound>,
    /// The health listener's socket, when it runs.
    pub(super) health: Option<Bound>,
    /// The `[auth.scopes]` subjects the auth interceptor checks.
    pub(super) scopes: ScopeSubjects,
}

impl Reloader {
    /// Load, validate and apply the config. On any error the running config
    /// stays as it was.
    pub(super) async fn reload(&self) -> anyhow::Result<ReloadOutcome> {
        // Reads files, hash lists among them.
        let source = self.source.clone();
        let config = tokio::task::spawn_blocking(move || source.load()).await??;
        // A list that can't match the running listener keeps the running config.
        let metrics_allow = config.metrics.allowed()?;
        let warnings = match (&self.metrics, &metrics_allow) {
            (Some(bound), Some(list)) => bound.check("metrics.allow", list)?,
            _ => Vec::new(),
        };
        let next_start = self.check_health_allow(&config);
        // `[webhook]` is restart-only: the running sink keeps delivering, and
        // one the next start can't build is said now.
        let next_webhook = self.check_webhook(&config);
        let next_secret = self.check_subject_secret(&config).await?;
        let level = config.app.log_level.clone();
        let scopes = config.auth.scopes.clone();
        let report = self.engine.reload(config).await?;
        // `[auth.scopes]` is reloadable, so the subjects read are the ones
        // applied, unless a newer reload applied its own already.
        if self.scopes.replace(
            report.generation, &scopes.admin, &scopes.blocklist, &scopes.calibrator,
        ) {
            tracing::info!(
                admin = ?scopes.admin,
                blocklist = ?scopes.blocklist,
                calibrator = ?scopes.calibrator,
                "applied [auth.scopes]"
            );
        }
        // `allow` is reloadable, so the list read is the one applied.
        let next = Published {
            generation: report.generation,
            metrics: metrics_allow.clone(),
        };
        if next.publish(&self.published)
            && let Some(bound) = &self.metrics
        {
            for warning in warnings {
                tracing::warn!("{warning}");
            }
            tracing::info!("{}", bound.describe("metrics", metrics_allow.as_deref()));
        }
        if let Some(filter) = &self.log_filter {
            filter.set_level(&level);
        }
        let mut problems = Vec::new();
        match next_start {
            Some(Ok(warnings)) => {
                for warning in warnings {
                    tracing::warn!("{warning} (from the next start on)");
                }
            }
            Some(Err(e)) => {
                let problem = format!("the next start will fail: {e}");
                tracing::warn!("{problem}");
                problems.push(problem);
            }
            None => {}
        }
        if let Some(e) = next_webhook {
            let problem = format!("the next start will fail: {e:#}");
            tracing::warn!("{problem}");
            problems.push(problem);
        }
        if let Some(e) = next_secret {
            let problem = format!("the next start will fail: {e}");
            tracing::warn!("{problem}");
            problems.push(problem);
        }
        Ok(ReloadOutcome::new(report, problems))
    }

    /// Why the next start can't get the subject secret `config` needs, when
    /// the running config names no secret file. When it names one, the engine
    /// refuses such a config itself.
    async fn check_subject_secret(&self, config: &Config) -> anyhow::Result<Option<ConfigError>> {
        let running = self.engine.config();
        if running.privacy.subject_key_secret_file.is_some() {
            return Ok(None);
        }
        let privacy = config.privacy.clone();
        let secret = tokio::task::spawn_blocking(move || privacy.subject_secret()).await?;
        Ok(secret
            .and_then(|secret| config.require_subject_secret(secret))
            .err())
    }

    /// Why the next start can't build the webhook sink of `config`, when its
    /// `[webhook]` differs from the running one.
    fn check_webhook(&self, config: &Config) -> Option<anyhow::Error> {
        if config.webhook == self.engine.config().webhook {
            return None;
        }
        config.webhook_sink().err()
    }

    /// A changed `[health].allow` in `config`, which applies at the next
    /// start, checked as that start will check it: against the health
    /// listener, while the next start binds the same address. `None` when
    /// there is nothing to check.
    fn check_health_allow(&self, config: &Config) -> Option<anyhow::Result<Vec<String>>> {
        let bound = self.health.as_ref()?;
        let running = self.engine.config();
        let (next, now) = (&config.health, &running.health);
        let same_address = next.enabled
            && next.port == now.port
            && next.bind_host(&config.app) == now.bind_host(&running.app);
        if !same_address || next.allow == now.allow {
            return None;
        }
        // The config is valid, so the list parses.
        let list = next.allowlist().ok().flatten()?;
        Some(bound.check("health.allow", &list))
    }

    /// Reload the config on SIGHUP.
    pub(super) fn reload_on_hangup(self) {
        #[cfg(unix)]
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let mut hangup = match signal(SignalKind::hangup()) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error = %e, "SIGHUP reload disabled");
                    return;
                }
            };
            while hangup.recv().await.is_some() {
                tracing::info!("SIGHUP received; reloading the config");
                if let Err(e) = self.reload().await {
                    tracing::error!(error = %format!("{e:#}"), "config reload failed; the running config stays");
                }
            }
        });
        #[cfg(not(unix))]
        let _ = self;
    }
}
