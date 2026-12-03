use apollo_domain::HashListEntry;

use super::PdqHash;

/// One entry of a hash list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListEntry {
    pub hash: PdqHash,
    pub category: u32,
}

impl From<&HashListEntry> for ListEntry {
    fn from(entry: &HashListEntry) -> Self {
        Self {
            hash: PdqHash::from(&entry.hash),
            category: entry.category,
        }
    }
}
