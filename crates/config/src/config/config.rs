//! Serde structs mirroring the TOML config (see `config.example.toml`).
//!
//! `architecture` is the model discriminator. Almost every field is optional via
//! [`crate::defaults`].

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::app_config::AppConfig;
use crate::auth_config::AuthConfig;
use crate::blocklist_config::BlocklistConfig;
use crate::cache_config::CacheConfig;
use crate::database::DatabaseConfig;
use crate::error::ConfigError;
use crate::health_config::HealthConfig;
use crate::limits_config::LimitsConfig;
use crate::metrics_config::MetricsConfig;
use crate::model::ModelConfig;
use crate::pipeline::PipelineConfig;
use crate::strategy::StrategyConfig;
use crate::tls_config::TlsConfig;
use crate::webhook_config::WebhookConfig;

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub app: AppConfig,
    #[serde(default)]
    pub webhook: Option<WebhookConfig>,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub tls: Option<TlsConfig>,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default)]
    pub cache: Option<CacheConfig>,
    #[serde(default)]
    pub metrics: MetricsConfig,
    #[serde(default)]
    pub health: HealthConfig,
    #[serde(default)]
    pub blocklist: BlocklistConfig,
    #[serde(default)]
    pub strategies: BTreeMap<String, StrategyConfig>,
    #[serde(default)]
    pub pipelines: BTreeMap<String, PipelineConfig>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
}

/// Parses TOML text; relative paths stay as written.
impl FromStr for Config {
    type Err = ConfigError;

    fn from_str(text: &str) -> Result<Self, ConfigError> {
        toml::from_str::<Self>(text).map_err(|e| {
            let mut msg = e.to_string();
            // A model's `early_exit` was renamed; say what it is now. (A
            // strategy's `early_exit = true` is a field, so never unknown.)
            if msg.contains("unknown field `early_exit`") {
                msg.push_str(
                    "a model's `early_exit` is now `trigger`: write `[models.<name>.trigger]` \
                     (or `trigger = { labels = [...], threshold = ... }`); a strategy's \
                     `early_exit = true` is unchanged\n",
                );
            }
            ConfigError::Parse(msg)
        })
    }
}
