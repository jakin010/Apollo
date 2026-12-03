use serde::{Deserialize, Serialize};

use crate::defaults;

/// `[database.sqlite]`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqliteConfig {
    #[serde(default = "crate::defaults::sqlite_path")]
    pub path: String,
    #[serde(default = "crate::defaults::wal")]
    pub wal: bool,
    #[serde(default = "crate::defaults::busy_timeout")]
    pub busy_timeout: u32,
    #[serde(default = "crate::defaults::sqlite_max_connections")]
    pub max_connections: u32,
}

impl Default for SqliteConfig {
    fn default() -> Self {
        Self {
            path: defaults::sqlite_path(),
            wal: defaults::wal(),
            busy_timeout: defaults::busy_timeout(),
            max_connections: defaults::sqlite_max_connections(),
        }
    }
}
