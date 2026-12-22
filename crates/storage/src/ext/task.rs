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

    /// A stored `metadata_json` read back: empty when `None`.
    fn metadata_from_stored(json: Option<&str>) -> Result<BTreeMap<String, String>>;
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

    fn metadata_from_stored(json: Option<&str>) -> Result<BTreeMap<String, String>> {
        match json {
            Some(json) => Ok(serde_json::from_str(json)?),
            None => Ok(BTreeMap::new()),
        }
    }
}
