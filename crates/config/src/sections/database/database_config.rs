use serde::{Deserialize, Serialize};

use super::postgres_config::PostgresConfig;
use super::sqlite_config::SqliteConfig;
use super::surrealdb_config::SurrealdbConfig;
use crate::config::defaults;

/// `[database]` — persistence backend selection plus per-backend config.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    #[serde(default)]
    pub backend: Backend,
    /// How long to keep finished tasks, and the tombstones of deleted ones
    /// (e.g. "30d"); `None` keeps forever.
    #[serde(default)]
    pub retention: Option<String>,
    /// Seconds a task's claim lasts unless its runner renews it (every third
    /// of this). With a shared database (SurrealDB), another instance takes a
    /// task over once its lease has lapsed this long. Keep it the same on every
    /// instance.
    #[serde(default = "crate::config::defaults::lease_secs")]
    pub lease_secs: u32,
    #[serde(default)]
    pub sqlite: Option<SqliteConfig>,
    #[serde(default)]
    pub postgres: Option<PostgresConfig>,
    #[serde(default)]
    pub surrealdb: Option<SurrealdbConfig>,
    /// Seconds a client's call waits for the database before it fails as
    /// unavailable, and that connecting to SurrealDB may take at startup. 0
    /// waits as long as it takes. Background work always waits.
    #[serde(default = "crate::config::defaults::database_timeout")]
    pub timeout: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            backend: Backend::Sqlite,
            retention: None,
            lease_secs: crate::config::defaults::lease_secs(),
            sqlite: None,
            postgres: None,
            surrealdb: None,
            timeout: defaults::database_timeout(),
        }
    }
}

/// Database backend. New backends are added here and in `apollo-storage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Backend {
    #[default]
    Sqlite,
    Postgres,
    Surrealdb,
}
