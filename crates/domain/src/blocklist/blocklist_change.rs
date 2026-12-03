use super::BlockedHash;

/// An entry as changed at a version of its list: added (or changed), or
/// removed (a tombstone, so instances that loaded it drop it too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistChange {
    pub entry: BlockedHash,
    pub removed: bool,
    /// The list version that wrote this state.
    pub version: u64,
}
