use serde::{Deserialize, Serialize};

use crate::config::defaults;

/// `[blocklist]` — PDQ blocklists kept in the database (`pdq` models with
/// `hash_source = "database"`). Both apply on reload.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BlocklistConfig {
    /// Seconds between checks for changes other instances made to the lists,
    /// from 1 to 3600. Each check reads one record per list; changes are only
    /// read when there are some.
    #[serde(default = "crate::config::defaults::blocklist_poll_secs")]
    pub poll_secs: u32,
    /// The most entries a list may hold: a write that would take this
    /// instance's copy of a list past it is refused. At least 1.
    #[serde(default = "crate::config::defaults::blocklist_max_entries")]
    pub max_entries: u64,
}

impl Default for BlocklistConfig {
    fn default() -> Self {
        Self {
            poll_secs: defaults::blocklist_poll_secs(),
            max_entries: defaults::blocklist_max_entries(),
        }
    }
}
