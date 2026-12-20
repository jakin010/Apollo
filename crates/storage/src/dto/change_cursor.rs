/// A [`BlocklistStore::blocklist_changes`](crate::BlocklistStore::blocklist_changes) cursor
/// and limit as stored values: the hash lowercased like the keys, the limit
/// bounded.
pub(crate) struct ChangeCursor {
    pub(crate) version: i64,
    pub(crate) hash: String,
    pub(crate) limit: i64,
}

impl ChangeCursor {
    /// `None` for a version past any that can be stored (an `i64`): nothing
    /// comes after it.
    pub(crate) fn new(after: (u64, &str), limit: usize) -> Option<Self> {
        Some(Self {
            version: i64::try_from(after.0).ok()?,
            hash: after.1.to_ascii_lowercase(),
            limit: Self::stored_limit(limit),
        })
    }

    /// `limit` as a query's `LIMIT`: at least 1, at most `u32::MAX` (the most
    /// SurrealDB takes).
    pub(super) fn stored_limit(limit: usize) -> i64 {
        i64::from(u32::try_from(limit.max(1)).unwrap_or(u32::MAX))
    }
}
