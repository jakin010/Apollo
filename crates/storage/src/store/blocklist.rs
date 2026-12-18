use async_trait::async_trait;

use apollo_domain::{BlockedHash, BlocklistChange, ListHeader};

use crate::{ListVersion, StorageError};

/// PDQ blocklists: headers, entries and their changes.
///
/// Shared PDQ blocklists: one record per list (its header), and one per
/// (list, hash) entry, stamped with the list version that last changed it. A
/// removed entry stays as a tombstone, so readers catching up from a version
/// drop it too; a tombstone keeps its hash and category, never its
/// reference. A list exists only once created: a missing list is never read
/// as an empty one.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait BlocklistStore: Send + Sync {
    /// Create the list `list` (version 0, a new random epoch, no entries)
    /// unless it exists. Returns its header afterwards, this call's or the
    /// existing one's.
    async fn blocklist_create(&self, list: &str) -> Result<ListHeader, StorageError>;

    /// The header of `list`; `None` when it doesn't exist.
    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>, StorageError>;

    /// Add `adds` (or change their category or reference) and remove
    /// `removes` from `list`, as `actor`, in one transaction under one new
    /// version; a removed entry drops its reference. Hashes are normalized
    /// (lowercase); one listed twice is refused with
    /// [`StorageError::Invalid`]. Entries that already are as asked are left
    /// alone, and a write that changes nothing leaves the version too. Fails
    /// with [`StorageError::NoSuchList`], writing nothing, when `list`
    /// doesn't exist; with [`StorageError::Contended`] when it kept
    /// conflicting with other writers (worth retrying later).
    ///
    /// The write is idempotent, so it is safe to run again after an error
    /// whose outcome is unknown (a lost answer); but then it may report
    /// `changed: 0` for a write that did land (see [`ListVersion`]). A
    /// caller that must see its write catches up from the version it last
    /// read, rather than taking the returned version to be its own.
    async fn blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion, StorageError>;

    /// Remove every active entry of `list` whose reference is `reference`
    /// (compared exactly), as `actor`, in one transaction under one new
    /// version, however many there are; rows of the wrong shape are left
    /// alone. Returns the write, as [`BlocklistStore::blocklist_apply`] does,
    /// and the hashes it removed (in hash order). Removing nothing leaves the
    /// version. Fails with [`StorageError::Invalid`] for an empty
    /// `reference`, and as [`BlocklistStore::blocklist_apply`] does
    /// otherwise.
    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>), StorageError>;

    /// Up to `limit` entries of `list` changed after `after` (a version and
    /// a hash, compared lowercased: `(0, "")` for all), removals included,
    /// in (version, hash) order. Rows of the wrong shape (written by hand)
    /// are left out. Read until a page comes back empty; empty for a list
    /// that doesn't exist.
    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>, StorageError>;

    /// Up to `limit` active (not removed) entries of `list` after the hash
    /// `after_hash` (compared lowercased; from the start with `None`), in
    /// hash order. Rows of the wrong shape are left out; empty for a list
    /// that doesn't exist.
    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>, StorageError>;

    /// The active (not removed) entry of `list` for `hash` (compared
    /// lowercased), read by its key. `None` when the list doesn't have it,
    /// has removed it, or doesn't exist; a row of the wrong shape reads as
    /// none too.
    async fn blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>, StorageError>;
}
