//! Reading the lists: this instance's copies and the database.

use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(test)]
use apollo_config::ModelConfig;
use apollo_domain::{BlockedHash, ListHeader};
#[cfg(test)]
use apollo_inference::PdqHash;
use apollo_storage::StorageError;

use crate::blocklist::ListHandle;
#[cfg(test)]
use crate::blocklist::RunList;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::lifecycle::Engine;

impl Engine {
    /// The handle of `list` for a client's call: one this instance's models
    /// match against, with the category ids they name.
    pub(super) fn served_list(
        &self, list: &str,
    ) -> Result<(Arc<ListHandle>, BTreeSet<u32>), EngineError> {
        let categories = self
            .config()
            .configured_lists()
            .remove(list)
            .ok_or_else(|| EngineError::UnknownList(list.to_string()))?;
        Ok((self.inner.blocklists.handle(list), categories))
    }

    /// Up to `limit` active entries of `list` after the hash `after_hash`
    /// (from the start with `None`), in hash order, read from the database,
    /// and the list's header (read first). Only for a list this instance's
    /// models match against.
    pub async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<(Vec<BlockedHash>, ListHeader), EngineError> {
        self.served_list(list)?;
        self.within(async {
            let store = &self.inner.store;
            let header = store
                .blocklist_header(list)
                .await?
                .ok_or_else(|| StorageError::NoSuchList(list.to_string()))?;
            let page = store.blocklist_page(list, after_hash, limit).await?;
            Ok((page, header))
        })
        .await
    }

    /// The active entry of `list` for `hash` (compared lowercased), read from
    /// the database: `None` when the list doesn't have it (never added, or
    /// removed). Only for a list this instance's models match against.
    pub async fn blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>, EngineError> {
        self.served_list(list)?;
        self.within(async {
            let store = &self.inner.store;
            let entry = store.blocklist_get(list, hash).await?;
            // No entry: say so for a list that isn't there either.
            if entry.is_none() && store.blocklist_header(list).await?.is_none() {
                return Err(StorageError::NoSuchList(list.to_string()).into());
            }
            Ok(entry)
        })
        .await
    }

    /// The header of `list` in the database. Only for a list this instance's
    /// models match against.
    pub async fn blocklist_version(&self, list: &str) -> Result<ListHeader, EngineError> {
        self.served_list(list)?;
        self.within(async {
            Ok(self
                .inner
                .store
                .blocklist_header(list)
                .await?
                .ok_or_else(|| StorageError::NoSuchList(list.to_string()))?)
        })
        .await
    }
}

#[cfg(test)]
impl Engine {
    /// The copy of the list `model` (named `label`) matches against, as a
    /// run takes it (see [`crate::blocklist::Blocklists::run_list`]).
    pub(crate) fn blocklist_copy(
        &self, model: &ModelConfig, label: &str,
    ) -> Result<Option<RunList>, EngineError> {
        self.inner.blocklists.run_list(model, label)
    }

    /// The version of this instance's copy of `list`, if it has one.
    pub(crate) fn blocklist_copy_version(&self, list: &str) -> Option<u64> {
        self.inner
            .blocklists
            .handle(list)
            .copy()
            .map(|c| c.version())
    }

    /// Whether this instance's copy of `list` holds `hash` (in any category).
    pub(crate) fn blocklist_copy_has(&self, list: &str, hash: &str) -> bool {
        let hash = hash.parse::<PdqHash>().expect("a hash");
        self.inner
            .blocklists
            .handle(list)
            .copy()
            .is_some_and(|c| c.entries().iter().any(|e| e.hash == hash))
    }
}
