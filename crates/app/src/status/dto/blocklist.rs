use apollo_engine::BlocklistStatus;
use serde::{Deserialize, Serialize};

/// One blocklist in the database, as this server has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Blocklist {
    pub list: String,
    /// The version of the server's copy; `None` until it loads.
    pub version: Option<u64>,
    pub entries: usize,
    /// The version in the database; `None` when it did not answer in time
    /// (or the list is missing).
    pub stored_version: Option<u64>,
    /// Syncs with the database that failed since start.
    pub sync_failures: u64,
}

impl From<BlocklistStatus> for Blocklist {
    fn from(status: BlocklistStatus) -> Self {
        Self {
            list: status.list,
            version: status.version,
            entries: status.entries,
            stored_version: status.stored_version,
            sync_failures: status.sync_failures,
        }
    }
}
