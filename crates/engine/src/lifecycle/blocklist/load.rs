//! Loading a list in full.

use std::collections::BTreeSet;

use apollo_domain::ListHeader;
use apollo_inference::{PdqHashIndex, PdqListEntry};
use apollo_storage::store::Storage;

use super::sync::SYNC_PAGE;
use crate::blocklist::ListHandle;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::lifecycle::Engine;

impl Engine {
    /// Load every list the config's models match against, in full, from the
    /// database: the startup step before tasks run. A list not in the
    /// database yet stays unloaded (its models' tasks fail as unavailable)
    /// until it is created, through this instance or another; this counts
    /// and logs as a failed sync. Any other failure (the database doesn't
    /// answer, say) fails the load, so the instance doesn't start matching
    /// against less than the list.
    pub async fn load_blocklists(&self) -> Result<(), EngineError> {
        let store = self.inner.store.as_ref();
        for (name, categories) in self.config().configured_lists() {
            let handle = self.inner.blocklists.handle(&name);
            let _sync = handle.sync.lock().await;
            if self
                .sync_read(store.blocklist_header(&name))
                .await?
                .is_none()
            {
                self.note_sync(&handle, Err(EngineError::missing_list(&name)));
                continue;
            }
            self.sync_list(store, &handle, &categories)
                .await
                .inspect_err(|_| self.inner.metrics.counters().blocklist(&name).sync_failed())?;
            if let Some(copy) = handle.copy() {
                tracing::info!(
                    list = %name,
                    version = copy.version(),
                    entries = copy.len(),
                    "loaded blocklist"
                );
            }
        }
        Ok(())
    }

    /// Load `handle`'s list in full, at `header`'s version: entries written
    /// while it reads may or may not be in it, and the next sync reads them
    /// again from that version.
    pub(super) async fn load_list(
        &self, store: &dyn Storage, handle: &ListHandle, header: ListHeader,
        categories: &BTreeSet<u32>,
    ) -> Result<(), EngineError> {
        let name = handle.name.as_str();
        // The stored count may be anything (edited by hand): bounded.
        let expected = header.count.min(self.config().blocklist.max_entries);
        let mut entries = Vec::with_capacity(usize::try_from(expected).unwrap_or(0));
        let mut unknown = 0;
        let mut after: Option<String> = None;
        loop {
            let page = self
                .sync_read(store.blocklist_page(name, after.as_deref(), SYNC_PAGE))
                .await?;
            let Some(last) = page.last() else { break };
            after = Some(last.hash.clone());
            for entry in page {
                // Storage leaves out a stored hash of the wrong shape.
                if let Ok(hash) = entry.hash.parse() {
                    if !categories.contains(&entry.category) {
                        unknown += 1;
                    }
                    entries.push(PdqListEntry {
                        hash,
                        category: entry.category,
                    });
                }
            }
        }
        self.note_unknown(name, unknown);
        // A list may hold millions of entries: sorted off the async threads.
        let index = tokio::task::spawn_blocking(move || {
            entries.sort_by_key(|e: &PdqListEntry| e.hash);
            entries.dedup_by_key(|e| e.hash);
            PdqHashIndex::new(header.version, header.epoch, entries)
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;
        // A copy loaded over a newer one (purged removals) replaces it too.
        handle.replace(index);
        Ok(())
    }
}
