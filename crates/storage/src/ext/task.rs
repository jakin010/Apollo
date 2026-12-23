use std::collections::BTreeMap;

use apollo_domain::task::Task;

use crate::error::{Result, StorageError};

pub(crate) trait TaskExt {
    /// The stored form of the task's metadata (`None` when empty).
    fn metadata_json(&self) -> Result<Option<String>>;

    /// The stored form of `threshold_version`.
    fn threshold_version_column(&self) -> Result<Option<i64>>;

    /// The stored form of a `threshold_version`.
    fn threshold_version_to_column(version: Option<u64>) -> Result<Option<i64>>;

    /// A stored deadline, in milliseconds, as [`Task::deadline_at`]: the
    /// nearest second.
    fn deadline_from_stored(ms: i64) -> i64;

    /// The stored `metadata_json` of the task `task_id` read back: empty when
    /// `None`.
    fn metadata_from_stored(task_id: &str, json: Option<&str>) -> Result<BTreeMap<String, String>>;
}

impl TaskExt for Task {
    fn metadata_json(&self) -> Result<Option<String>> {
        if self.metadata.is_empty() {
            Ok(None)
        } else {
            Ok(Some(serde_json::to_string(&self.metadata)?))
        }
    }

    fn threshold_version_column(&self) -> Result<Option<i64>> {
        Self::threshold_version_to_column(self.threshold_version)
    }

    fn threshold_version_to_column(version: Option<u64>) -> Result<Option<i64>> {
        version
            .map(i64::try_from)
            .transpose()
            .map_err(|_| StorageError::Invalid("`threshold_version` is too large to store".into()))
    }

    fn deadline_from_stored(ms: i64) -> i64 {
        ms.saturating_add(500).div_euclid(1000)
    }

    fn metadata_from_stored(task_id: &str, json: Option<&str>) -> Result<BTreeMap<String, String>> {
        match json {
            Some(json) => serde_json::from_str(json)
                .map_err(|_| StorageError::unreadable(task_id, "metadata")),
            None => Ok(BTreeMap::new()),
        }
    }
}
