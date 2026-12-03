/// One list's state, for `apollo status` and the metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistStatus {
    pub list: String,
    /// The version of this instance's copy; `None` until it loads.
    pub version: Option<u64>,
    /// Entries in the copy.
    pub entries: usize,
    /// The list's version in the database, when status could read it.
    pub stored_version: Option<u64>,
    /// Syncs that failed since start.
    pub sync_failures: u64,
}
