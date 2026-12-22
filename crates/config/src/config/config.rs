//! Serde structs mirroring the TOML config (see `config.example.toml`).
//!
//! `architecture` is the model discriminator. Almost every field is optional via
//! [`crate::config::defaults`].

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::judge::JudgeConfig;
use crate::model::ModelConfig;
use crate::plan::PlanConfig;
use crate::sections::AppConfig;
use crate::sections::AuthConfig;
use crate::sections::BlocklistConfig;
use crate::sections::CacheConfig;
use crate::sections::DatabaseConfig;
use crate::sections::HealthConfig;
use crate::sections::InferenceConfig;
use crate::sections::LimitsConfig;
use crate::sections::MetricsConfig;
use crate::sections::PrivacyConfig;
use crate::sections::TlsConfig;
use crate::sections::WebhookConfig;
use crate::strategy::StrategyConfig;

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
    pub inference: InferenceConfig,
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
    pub privacy: PrivacyConfig,
    #[serde(default)]
    pub strategies: BTreeMap<String, StrategyConfig>,
    #[serde(default)]
    pub plans: BTreeMap<String, PlanConfig>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default)]
    pub judges: BTreeMap<String, JudgeConfig>,
}

/// Parses TOML text; relative paths stay as written.
impl FromStr for Config {
    type Err = ConfigError;

    fn from_str(text: &str) -> Result<Self, ConfigError> {
        toml::from_str::<Self>(text).map_err(|e| {
            let mut msg = ConfigError::at(e.message(), text, e.span());
            // A model's `early_exit` was renamed; say what it is now. (A
            // strategy's `early_exit = true` is a field, so never unknown.)
            if msg.contains("unknown field `early_exit`") {
                msg.push_str(
                    "\na model's `early_exit` is now `trigger`: write `[models.<name>.trigger]` \
                     (or `trigger = { labels = [...], threshold = ... }`); a strategy's \
                     `early_exit = true` is unchanged\n",
                );
            }
            ConfigError::Parse(msg)
        })
    }
}
