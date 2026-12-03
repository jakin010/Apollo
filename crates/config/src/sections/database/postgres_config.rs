use serde::{Deserialize, Serialize};

use crate::values::Secret;

/// `[database.postgres]` — future backend.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PostgresConfig {
    pub host: String,
    #[serde(default = "crate::config::defaults::pg_port")]
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub password: Option<Secret>,
    pub dbname: String,
    #[serde(default)]
    pub sslmode: Option<String>,
    #[serde(default = "crate::config::defaults::pg_max_connections")]
    pub max_connections: u32,
}
