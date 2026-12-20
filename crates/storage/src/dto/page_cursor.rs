use super::ChangeCursor;

/// A [`BlocklistStore::blocklist_page`](crate::BlocklistStore::blocklist_page) cursor and
/// limit as stored values (see [`ChangeCursor`]).
pub(crate) struct PageCursor {
    pub(crate) after: String,
    pub(crate) limit: i64,
}

impl PageCursor {
    pub(crate) fn new(after_hash: Option<&str>, limit: usize) -> Self {
        Self {
            after: after_hash.unwrap_or("").to_ascii_lowercase(),
            limit: ChangeCursor::stored_limit(limit),
        }
    }
}
