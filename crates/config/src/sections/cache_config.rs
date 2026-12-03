use serde::{Deserialize, Serialize};

/// Result cache (optional). When present and `enabled`, model outputs are cached
/// by content hash (with a url→content-hash hint) so identical inputs skip
/// inference. A bare `[cache]` section turns it on.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    /// Master switch. Defaults to true so `[cache]` alone enables caching.
    #[serde(default = "crate::config::defaults::cache_enabled")]
    pub enabled: bool,
    /// Freshness window in seconds; entries older than this are ignored (and
    /// eligible for purge). Omit for entries that never expire.
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}
