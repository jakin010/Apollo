//! `apollo-config` — TOML configuration: types, defaults, load, validate, edit.
//!
//! - [`Config`]   — serde structs mirroring the TOML, one file per section
//! - [`defaults`] — default values for optional fields
//! - [`load`]     — discovery + parsing (resolution order) + run-only overrides
//! - [`validate`] — invariants (reference integrity, sampling params, ...)
//! - [`edit`]     — format-preserving `get` / `set` / `remove` + default creation
//! - [`allow`]    — [`Allowlist`], the peers a monitoring listener admits
//! - [`error`]    — [`ConfigError`]

pub mod allow;
mod app_config;
mod auth_config;
mod blocklist_config;
mod cache_config;
mod config;
mod database;
pub mod defaults;
pub mod edit;
pub mod error;
mod health_config;
mod limits_config;
pub mod load;
mod metrics_config;
mod model;
mod pipeline;
mod strategy;
pub mod taxonomy;
mod tls_config;
pub mod units;
pub mod validate;
mod webhook_config;

#[cfg(test)]
mod tests;

pub use allow::Allowlist;
pub use app_config::{AppConfig, DevicePreference};
pub use auth_config::AuthConfig;
pub use blocklist_config::BlocklistConfig;
pub use cache_config::CacheConfig;
pub use config::Config;
pub use database::{Backend, DatabaseConfig, PostgresConfig, SqliteConfig, SurrealdbConfig};
pub use error::ConfigError;
pub use health_config::HealthConfig;
pub use limits_config::LimitsConfig;
pub use load::Overrides;
pub use metrics_config::MetricsConfig;
pub use model::{HashSource, ModelConfig, TriggerConfig};
pub use pipeline::{PipelineConfig, PipelineStep, StepModels, StopIf};
pub use strategy::{SamplingKind, SamplingStep, StrategyConfig};
pub use taxonomy::{TaxonChild, Taxonomy};
pub use tls_config::TlsConfig;
pub use webhook_config::WebhookConfig;
