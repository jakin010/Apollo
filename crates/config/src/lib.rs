//! `apollo-config` — TOML configuration: types, defaults, load, validate, edit.
//!
//! - [`Config`]   — serde structs mirroring the TOML, one file per section
//! - [`Config::load`] — discovery + parsing (resolution order); [`Overrides`] for one run
//! - [`Config::validate`] — invariants (reference integrity, sampling params, ...)
//! - [`ConfigDocument`] — format-preserving `get` / `set` / `remove` + default creation
//! - [`Duration`] — a length of time as a person writes it (`30d`)
//! - [`Allowlist`] — the peers a monitoring listener admits
//! - [`ConfigError`] — what can go wrong

mod allowlist;
mod app_config;
mod auth_config;
mod blocklist_config;
mod cache_config;
mod config;
mod database;
mod defaults;
mod document;
mod duration;
mod error;
mod health_config;
mod limits_config;
mod metrics_config;
mod model;
mod pipeline;
mod strategy;
mod taxonomy;
mod tls_config;
mod units;
mod webhook_config;

pub use allowlist::Allowlist;
pub use app_config::{AppConfig, DevicePreference};
pub use auth_config::AuthConfig;
pub use blocklist_config::BlocklistConfig;
pub use cache_config::CacheConfig;
pub use config::{Config, Overrides};
pub use database::{Backend, DatabaseConfig, PostgresConfig, SqliteConfig, SurrealdbConfig};
pub use document::ConfigDocument;
pub use duration::{Duration, DurationError};
pub use error::ConfigError;
pub use health_config::HealthConfig;
pub use limits_config::LimitsConfig;
pub use metrics_config::MetricsConfig;
pub use model::{HashSource, ModelConfig, TriggerConfig};
pub use pipeline::{PipelineConfig, PipelineStep, StepModels, StopIf};
pub use strategy::{SamplingKind, SamplingStep, StrategyConfig};
pub use taxonomy::{TaxonChild, Taxonomy};
pub use tls_config::TlsConfig;
pub use webhook_config::WebhookConfig;
