//! `apollo-config` — TOML configuration: types, defaults, load, validate, edit.
//!
//! - [`Config`]   — serde structs mirroring the TOML, one file per section
//! - [`Config::load`] — discovery + parsing (resolution order); [`Overrides`] for one run
//! - [`Config::validate`] — invariants (reference integrity, sampling params, ...)
//! - [`ConfigDocument`] — format-preserving `get` / `set` / `remove` + default creation
//! - [`Duration`] — a length of time as a person writes it (`30d`)
//! - [`Secret`] — a password or key that `Debug` hides
//! - [`Allowlist`] — the peers a monitoring listener admits
//! - [`ConfigError`] — what can go wrong
//!
//! Where things are:
//!
//! - `config`   — the whole config: load, overrides, validate, defaults, edit
//! - `sections` — the settings types, one file per TOML section
//! - `model`    — `[models.<label>]`, triggers, label maps and taxonomy files
//! - `pipeline` — `[pipelines.<name>]` and their steps
//! - `strategy` — `[strategies.<name>]` and their sampling steps
//! - `values`   — allow lists, lengths of time, sizes and secrets

mod config;
mod error;
mod model;
mod pipeline;
mod sections;
mod strategy;
mod values;

pub use config::{Config, ConfigDocument, Overrides};
pub use error::ConfigError;
pub use model::{
    HashSource, LabelMap, LabelMapError, ModelConfig, TaxonChild, Taxonomy, TriggerConfig,
};
pub use pipeline::{PipelineConfig, PipelineStep, StepModels, StopIf};
pub use sections::{
    AppConfig, AuthConfig, Backend, BlocklistConfig, CacheConfig, DatabaseConfig, DevicePreference,
    HealthConfig, LimitsConfig, MetricsConfig, PostgresConfig, SqliteConfig, SurrealdbConfig,
    TlsConfig, WebhookConfig,
};
pub use strategy::{SamplingKind, SamplingStep, StrategyConfig};
pub use values::{Allowlist, Duration, DurationError, Secret};
