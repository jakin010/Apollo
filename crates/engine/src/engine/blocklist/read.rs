//! Reading the lists: this instance's copies and the database.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use apollo_config::{Config, ModelConfig};
use apollo_domain::{BlockedHash, ListHeader};
#[cfg(test)]
use apollo_inference::PdqHash;
use apollo_storage::StorageError;

use crate::Engine;
use crate::blocklist::{ListHandle, RunList};
use crate::dto::BlocklistStatus;
use crate::error::EngineError;
use crate::ext::{ConfigExt, ModelConfigExt};

impl Engine {
    /// The handle of list `name`, made on first use.
    pub(super) fn list_handle(&self, name: &str) -> Arc<ListHandle> {
        self.inner.blocklists.handle(name)
    }

    /// The copy of the list model `label` (configured as `model`) matches
    /// against, for one run of it: `None` for a model without a database
    /// list; unavailable while the list hasn't loaded, so the input isn't
    /// matched against nothing.
    pub(crate) fn blocklist_copy(
        &self, model: &ModelConfig, label: &str,
    ) -> Result<Option<RunList>, EngineError> {
        let Some(list) = model.database_list() else {
            return Ok(None);
        };
        match self.list_handle(list).copy() {
            Some(copy) => Ok(Some(RunList {
                model: Arc::new(model.clone()),
                copy,
            })),
            None => Err(EngineError::ModelUnavailable(format!(
                "model '{label}': its blocklist '{list}' hasn't loaded from the database yet"
            ))),
        }
    }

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
        Ok((self.list_handle(list), categories))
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
            let storage = &self.inner.storage;
            let header = storage
                .blocklist_header(list)
                .await?
                .ok_or_else(|| StorageError::NoSuchList(list.to_string()))?;
            let page = storage.blocklist_page(list, after_hash, limit).await?;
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
            let storage = &self.inner.storage;
            let entry = storage.blocklist_get(list, hash).await?;
            // No entry: say so for a list that isn't there either.
            if entry.is_none() && storage.blocklist_header(list).await?.is_none() {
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
                .storage
                .blocklist_header(list)
                .await?
                .ok_or_else(|| StorageError::NoSuchList(list.to_string()))?)
        })
        .await
    }

    /// The configured lists' state, each with its database version from
    /// `stored` (read by status).
    pub(crate) fn blocklist_status(&self, stored: &BTreeMap<String, u64>) -> Vec<BlocklistStatus> {
        self.config()
            .configured_lists()
            .into_keys()
            .map(|name| {
                let copy = self.list_handle(&name).copy();
                BlocklistStatus {
                    version: copy.as_ref().map(|c| c.version()),
                    entries: copy.as_ref().map_or(0, |c| c.len()),
                    stored_version: stored.get(&name).copied(),
                    sync_failures: self
                        .inner
                        .metrics
                        .blocklist(&name)
                        .sync_failures
                        .load(Ordering::Relaxed),
                    list: name,
                }
            })
            .collect()
    }

    /// Status's read of the configured lists' versions in the database. Best
    /// effort: a list whose header can't be read is left out (and logged), so
    /// it doesn't cost status the rest of its read.
    pub(crate) async fn stored_blocklist_versions(&self, config: &Config) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for name in config.configured_lists().into_keys() {
            match self.inner.storage.blocklist_header(&name).await {
                Ok(Some(header)) => {
                    out.insert(name, header.version);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!(list = %name, error = %e, "status: reading a blocklist's version");
                }
            }
        }
        out
    }
}

#[cfg(test)]
impl Engine {
    /// The version of this instance's copy of `list`, if it has one.
    pub(crate) fn blocklist_copy_version(&self, list: &str) -> Option<u64> {
        self.list_handle(list).copy().map(|c| c.version())
    }

    /// Whether this instance's copy of `list` holds `hash` (in any category).
    pub(crate) fn blocklist_copy_has(&self, list: &str, hash: &str) -> bool {
        let hash = hash.parse::<PdqHash>().expect("a hash");
        self.list_handle(list)
            .copy()
            .is_some_and(|c| c.entries().iter().any(|e| e.hash == hash))
    }
}
