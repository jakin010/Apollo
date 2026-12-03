//! `apollo-config` — TOML configuration: schema, defaults, load, validate, edit.
//!
//! - [`schema`]   — serde structs mirroring the TOML
//! - [`defaults`] — default values for optional fields
//! - [`load`]     — discovery + parsing (resolution order) + run-only overrides
//! - [`validate`] — invariants (reference integrity, sampling params, ...)
//! - [`edit`]     — format-preserving `get` / `set` / `remove` + default creation
//! - [`allow`]    — [`Allowlist`], the peers a monitoring listener admits
//! - [`error`]    — [`ConfigError`]

pub mod allow;
pub mod defaults;
pub mod edit;
pub mod error;
pub mod load;
pub mod schema;
pub mod taxonomy;
pub mod units;
pub mod validate;

#[cfg(test)]
mod tests;

pub use allow::Allowlist;
pub use error::ConfigError;
pub use load::Overrides;
pub use schema::{
    Aggregation, AppConfig, AuthConfig, Backend, BlocklistConfig, CacheConfig, Config,
    DatabaseConfig, DevicePreference, HashSource, HealthConfig, LimitsConfig, MetricsConfig,
    ModelConfig, PipelineConfig, PipelineStep, PostgresConfig, SamplingKind, SamplingStep,
    SqliteConfig, StepModels, StopIf, StrategyConfig, SurrealdbConfig, TlsConfig, TriggerConfig,
    WebhookConfig,
};
pub use taxonomy::{TaxonChild, Taxonomy};
