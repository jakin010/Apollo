use std::fmt;

/// One entry of a blocklist: a PDQ hash, the category it blocks, and where it
/// came from.
#[derive(Clone, PartialEq, Eq)]
pub struct BlockedHash {
    /// 64 lowercase hex digits, as [`PdqHex`](super::PdqHex) writes them.
    pub hash: String,
    /// The category id (a key of the model's `categories`).
    pub category: u32,
    /// What the entry refers to (a case or report id), for the list's
    /// owners. Never logged.
    pub reference: Option<String>,
}

impl fmt::Debug for BlockedHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockedHash")
            .field("hash", &self.hash)
            .field("category", &self.category)
            .field("reference", &self.reference.as_ref().map(|_| "…"))
            .finish()
    }
}
