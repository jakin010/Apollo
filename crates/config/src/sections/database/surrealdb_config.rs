use serde::{Deserialize, Serialize};

/// `[database.surrealdb]` — remote SurrealDB backend.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SurrealdbConfig {
    pub url: String,
    pub namespace: String,
    pub database: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}
