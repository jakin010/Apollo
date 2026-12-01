//! Shared PDQ blocklists: lists of hashes kept in the database, each change
//! numbered by the list's version.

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

/// An entry as changed at a version of its list: added (or changed), or
/// removed (a tombstone, so instances that loaded it drop it too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistChange {
    pub entry: BlockedHash,
    pub removed: bool,
    /// The list version that wrote this state.
    pub version: u64,
}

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

/// `hash` as stored: 64 lowercase hex digits. `None` when it is not a PDQ
/// hash. Upper- and lowercase spellings of a hash are one entry.
pub fn normalize_hash(hash: &str) -> Option<String> {
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_normalized_to_lowercase() {
        let lower = "0123456789abcdef".repeat(4);
        assert_eq!(normalize_hash(&lower.to_uppercase()), Some(lower.clone()));
        assert_eq!(normalize_hash(&lower), Some(lower.clone()));
        assert_eq!(normalize_hash(&lower[1..]), None);
        assert_eq!(normalize_hash(&format!("{}g", &lower[1..])), None);
        assert_eq!(normalize_hash(""), None);
    }
}
