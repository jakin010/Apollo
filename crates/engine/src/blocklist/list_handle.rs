use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use apollo_inference::{PdqHash, PdqHashIndex};

use crate::error::EngineError;
use crate::ext::PdqHashIndexExt;

/// One list's copy.
pub(crate) struct ListHandle {
    pub(crate) name: String,
    /// `None` until the list first loads.
    copy: RwLock<Option<Arc<PdqHashIndex>>>,
    /// Serializes syncs and local applies, so versions are applied in order.
    pub(crate) sync: tokio::sync::Mutex<()>,
    /// The last sync failed: logged once, until one succeeds.
    pub(crate) failing: AtomicBool,
    /// Why the database's list is no longer the one the copy follows
    /// (another epoch, or a version that went back), once seen: for good,
    /// so the copy never resumes following, or mixes in, another history.
    diverged: Mutex<Option<String>>,
}

impl ListHandle {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            copy: RwLock::new(None),
            sync: tokio::sync::Mutex::new(()),
            failing: AtomicBool::new(false),
            diverged: Mutex::new(None),
        }
    }

    /// The error every sync and write of a diverged list fails with, if the
    /// list diverged.
    pub(crate) fn divergence(&self) -> Option<EngineError> {
        self.diverged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map(EngineError::Blocklist)
    }

    /// Mark the list diverged from the copy, for `why` (kept if it already
    /// was), and the error for it. Logged when first seen.
    pub(crate) fn diverge(&self, why: String) -> EngineError {
        let mut diverged = self
            .diverged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if diverged.is_none() {
            tracing::error!(
                list = %self.name,
                error = %why,
                "blocklist diverged from this instance's copy; matching against the copy, \
                 which no longer follows the database, until a restart"
            );
        }
        EngineError::Blocklist(diverged.get_or_insert(why).clone())
    }

    /// The copy, if the list has loaded.
    pub(crate) fn copy(&self) -> Option<Arc<PdqHashIndex>> {
        self.copy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replace the copy with `index`, if it is newer (or the list hadn't
    /// loaded). Returns whether it did.
    pub(crate) fn publish(&self, index: PdqHashIndex) -> bool {
        let mut copy = self
            .copy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if copy
            .as_ref()
            .is_some_and(|c| c.version() >= index.version())
        {
            return false;
        }
        *copy = Some(Arc::new(index));
        true
    }

    /// Publish `copy` with `changes` applied, at `version`. Copying a large
    /// list takes a while, so it runs off the async threads.
    pub(crate) async fn apply(
        &self, copy: Arc<PdqHashIndex>, version: u64, changes: BTreeMap<PdqHash, Option<u32>>,
    ) -> Result<(), EngineError> {
        let index = tokio::task::spawn_blocking(move || copy.with_changes(version, changes))
            .await
            .map_err(|e| EngineError::Join(e.to_string()))?;
        self.publish(index);
        Ok(())
    }

    /// Replace the copy with `index`, even if it isn't newer.
    pub(crate) fn replace(&self, index: PdqHashIndex) {
        *self
            .copy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(index));
    }

    /// Why it diverged when the list in the database has another epoch than
    /// the copy.
    pub(crate) fn another_list(&self) -> String {
        format!(
            "blocklist '{}' in the database is another list than the one loaded \
             (recreated, or another database); restart to load it",
            self.name
        )
    }
}
