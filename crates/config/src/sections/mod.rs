//! The settings types, one file per section of the TOML file. Models, pipelines
//! and strategies have folders of their own.

mod app_config;
mod auth_config;
mod blocklist_config;
mod cache_config;
mod database;
mod health_config;
mod inference_config;
mod limits_config;
mod metrics_config;
mod tls_config;
mod webhook_config;

pub use app_config::{AppConfig, DevicePreference};
pub use auth_config::AuthConfig;
pub use blocklist_config::BlocklistConfig;
pub use cache_config::CacheConfig;
pub use database::{Backend, DatabaseConfig, PostgresConfig, SqliteConfig, SurrealdbConfig};
pub use health_config::HealthConfig;
pub use inference_config::InferenceConfig;
pub use limits_config::LimitsConfig;
pub use metrics_config::MetricsConfig;
pub use tls_config::TlsConfig;
pub use webhook_config::WebhookConfig;
