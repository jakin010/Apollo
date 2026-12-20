/// What [`BlocklistStore::blocklist_apply`](crate::BlocklistStore::blocklist_apply) did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListVersion {
    /// The list's version after the write: the one this write made, or the
    /// current one when it changed nothing.
    pub version: u64,
    /// The list's epoch, read in the write's transaction: which list (of
    /// those ever made under this name) the version belongs to.
    pub epoch: String,
    /// Entries the write changed (added, changed or removed); 0 when every
    /// entry already was as asked, and the version was left alone. A write
    /// run again (say, after its answer was lost) reads 0 here too, though
    /// the first run made a version: `changed: 0` says the list now holds
    /// what was asked, not that it did before.
    pub changed: u64,
}
