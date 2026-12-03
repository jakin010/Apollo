use std::path::PathBuf;

use anyhow::{Context, anyhow};
use apollo_config::{Config, Overrides};

use super::StartArgs;

/// Where the config comes from, so a reload reads it the same way.
#[derive(Clone)]
pub(super) struct ConfigSource {
    /// `--config`, or `None` for the default location.
    pub(super) path: Option<PathBuf>,
    /// The run-only command-line overrides, re-applied on every reload.
    pub(super) overrides: Overrides,
}

impl ConfigSource {
    /// Load, apply the overrides, and validate.
    pub(super) fn load(&self) -> anyhow::Result<Config> {
        let mut config = Config::load(self.path.as_deref()).context("loading config")?;
        config.apply_overrides(&self.overrides);
        config.validate().context("config is invalid")?;
        if !config.has_models() {
            return Err(anyhow!(
                "no models configured — nothing to serve; add a [models.<label>] section"
            ));
        }
        Ok(config)
    }
}

impl From<&StartArgs> for ConfigSource {
    fn from(args: &StartArgs) -> Self {
        Self {
            path: args.config.clone(),
            overrides: Overrides {
                endpoint: args.endpoint.clone(),
                port: args.port,
                webhook_url: args.webhook_url.clone(),
                health_port: args.health_port,
                metrics_port: args.metrics_port,
            },
        }
    }
}
