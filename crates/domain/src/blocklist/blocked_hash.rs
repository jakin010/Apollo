/// One entry of a blocklist: a PDQ hash, the category it blocks, and where it
/// came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedHash {
    /// 64 lowercase hex digits, as [`normalize_hash`] writes them.
    pub hash: String,
    /// The category id (a key of the model's `categories`).
    pub category: u32,
    /// What the entry refers to (a case or report id), for the list's
    /// owners. Never logged.
    pub reference: Option<String>,
}

/// `hash` as stored: 64 lowercase hex digits. `None` when it is not a PDQ
/// hash. Upper- and lowercase spellings of a hash are one entry.
pub fn normalize_hash(hash: &str) -> Option<String> {
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}
