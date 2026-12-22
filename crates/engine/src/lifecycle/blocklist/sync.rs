//! Keeping the copies in step with the database.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use apollo_domain::BlocklistChange;
use apollo_storage::StorageError;
use apollo_storage::store::Storage;

use crate::blocklist::ListHandle;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::lifecycle::Engine;
use crate::lifecycle::engine::Inner;

/// Entries read per page while syncing a list.
pub(super) const SYNC_PAGE: usize = 5_000;

/// The longest one database read of a sync waits when `[database].timeout`
/// is 0 (no limit): a sync holds its list's lock, so it must end.
const SYNC_READ_LIMIT: Duration = Duration::from_secs(30);

impl Engine {
    /// Starts syncing the lists every `[blocklist].poll_secs`, until the
    /// last clone is dropped. The wait is slept a second at a time against
    /// the current config, so a reload that shortens it applies within a
    /// second. On SQLite, only this instance writes, but a pass is one cheap
    /// header read per list unless something changed.
    pub(in crate::lifecycle) fn spawn_blocklist_sync(&self) {
        // Weak, so the loop keeps nothing alive.
        let inner: Weak<Inner> = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                let mut waited = 0;
                loop {
                    let Some(inner) = inner.upgrade() else {
                        return;
                    };
                    if waited >= (Engine { inner }).config().blocklist.poll_secs {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    waited += 1;
                }
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                Engine { inner }.sync_blocklists().await;
            }
        });
    }

    /// One sync pass over the configured lists. A failure keeps the list's
    /// copy as it is and counts, and is logged once until a pass succeeds.
    /// Copies of lists no model matches against any more are dropped.
    pub(crate) async fn sync_blocklists(&self) {
        let lists = self.config().configured_lists();
        self.inner
            .blocklists
            .retain(|name| lists.contains_key(name));
        for (name, categories) in &lists {
            let handle = self.inner.blocklists.handle(name);
            let _sync = handle.sync.lock().await;
            let result = self
                .sync_list(self.inner.store.as_ref(), &handle, categories)
                .await;
            self.note_sync(&handle, result);
        }
    }

    /// Count and log a sync's outcome: a failure once, and the recovery.
    pub(super) fn note_sync(&self, handle: &ListHandle, result: Result<(), EngineError>) {
        match result {
            Ok(()) => {
                if handle.failing.swap(false, Ordering::SeqCst) {
                    tracing::info!(list = %handle.name, "blocklist syncing again");
                }
            }
            Err(e) => {
                self.inner
                    .metrics
                    .counters()
                    .blocklist(&handle.name)
                    .sync_failed();
                if !handle.failing.swap(true, Ordering::SeqCst) {
                    tracing::warn!(
                        list = %handle.name,
                        version = handle.copy().map(|c| c.version()),
                        error = %e,
                        "blocklist sync failed; matching against the copy this instance has \
                         until it succeeds"
                    );
                }
            }
        }
    }

    /// `read`, given at most `[database].timeout` (or [`SYNC_READ_LIMIT`]).
    pub(super) async fn sync_read<T>(
        &self, read: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<T, EngineError> {
        let limit = match self.config().database.timeout {
            0 => SYNC_READ_LIMIT,
            secs => Duration::from_secs(secs.into()),
        };
        tokio::time::timeout(limit, read)
            .await
            .unwrap_or(Err(StorageError::Timeout(limit)))
            .map_err(EngineError::from)
    }

    /// Bring `handle`'s copy up to the database's list, read from `store`:
    /// in full when it has none (or removals it needs were purged), otherwise
    /// the changes after its version. `categories`: the ids the models name.
    /// The caller holds `handle.sync`.
    pub(super) async fn sync_list(
        &self, store: &dyn Storage, handle: &ListHandle, categories: &BTreeSet<u32>,
    ) -> Result<(), EngineError> {
        let name = handle.name.as_str();
        if let Some(e) = handle.divergence() {
            return Err(e);
        }
        let header = self
            .sync_read(store.blocklist_header(name))
            .await?
            .ok_or_else(|| EngineError::missing_list(name))?;
        let Some(copy) = handle.copy() else {
            return self.load_list(store, handle, header, categories).await;
        };
        if header.epoch != copy.epoch() {
            return Err(handle.diverge(handle.another_list()));
        }
        if header.version < copy.version() {
            return Err(handle.diverge(format!(
                "blocklist '{name}' went back to version {} in the database, behind the {} \
                 loaded (a restored database?); restart to load it",
                header.version,
                copy.version()
            )));
        }
        // Same epoch, same version: the same list, as far as can be told
        // (a restore caught up since the last look isn't seen).
        if header.version == copy.version() {
            return Ok(());
        }
        if header.purged_version > copy.version() {
            // Removals the copy needs were purged: only a full load has them.
            return self.load_list(store, handle, header, categories).await;
        }
        let mut changes = BTreeMap::new();
        let mut unknown = 0;
        // After every row of the copy's version: hashes are never empty, so
        // `(v + 1, "")` comes before every row of a later version.
        let mut cursor = (copy.version() + 1, String::new());
        // Every version up to the header's was committed before it was read,
        // even one whose rows were all left out as malformed; rows of later
        // versions may come in too.
        let mut top = header.version;
        loop {
            let page = self
                .sync_read(store.blocklist_changes(name, (cursor.0, &cursor.1), SYNC_PAGE))
                .await?;
            let Some(last) = page.last() else { break };
            cursor = (last.version, last.entry.hash.clone());
            for BlocklistChange {
                entry,
                removed,
                version,
            } in page
            {
                // Storage leaves out a stored hash of the wrong shape.
                let Ok(hash) = entry.hash.parse() else {
                    continue;
                };
                top = top.max(version);
                if !removed && !categories.contains(&entry.category) {
                    unknown += 1;
                }
                changes.insert(hash, (!removed).then_some(entry.category));
            }
        }
        self.note_unknown(name, unknown);
        handle.apply(copy, top, changes).await?;
        Ok(())
    }

    /// Count `n` entries of `list` whose category no model here names. They
    /// still match, under their id with no name.
    pub(super) fn note_unknown(&self, list: &str, n: u64) {
        if n == 0 {
            return;
        }
        self.inner
            .metrics
            .counters()
            .blocklist(list)
            .unknown_categories
            .fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            list = %list,
            entries = n,
            "blocklist entries have a category no model here names; they match under their id, \
             without a name"
        );
    }
}

#[cfg(test)]
impl Engine {
    /// Sync `list` from `store` now, as a poll would (counted and logged
    /// like one).
    pub(crate) async fn sync_blocklist_from(&self, store: &dyn Storage, list: &str) {
        let categories = self
            .config()
            .configured_lists()
            .remove(list)
            .expect("a configured list");
        let handle = self.inner.blocklists.handle(list);
        let _sync = handle.sync.lock().await;
        let result = self.sync_list(store, &handle, &categories).await;
        self.note_sync(&handle, result);
    }
}
