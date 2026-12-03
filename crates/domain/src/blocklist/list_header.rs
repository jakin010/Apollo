/// A blocklist's state, as one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListHeader {
    /// Bumped by every write that changed an entry; 0 for a new list.
    pub version: u64,
    /// Random, set when the list is created: a different epoch is a different
    /// list (recreated, or another database), whatever its version says.
    pub epoch: String,
    /// Active (not removed) entries.
    pub count: u64,
    /// Removals at or below this version may have been purged, so a reader
    /// behind it must load the list in full. 0 until purging exists.
    pub purged_version: u64,
}
