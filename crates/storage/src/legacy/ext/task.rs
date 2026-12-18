use apollo_domain::Task;

use crate::error::Result;

pub(crate) trait TaskExt {
    /// The stored form of the task's metadata (`None` when empty).
    fn metadata_json(&self) -> Result<Option<String>>;
}

impl TaskExt for Task {
    fn metadata_json(&self) -> Result<Option<String>> {
        if self.metadata.is_empty() {
            Ok(None)
        } else {
            Ok(Some(serde_json::to_string(&self.metadata)?))
        }
    }
}
