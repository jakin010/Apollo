use surrealdb::types::SurrealValue;

use crate::dto::TaskRef;
use crate::error::{Result, StorageError};

/// A `task_refs` record without its task's id.
#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct TaskRefRow {
    pub(in crate::backends::surreal) part: i64,
    pub(in crate::backends::surreal) source_id: String,
    pub(in crate::backends::surreal) copy_json: Option<String>,
}

impl TaskRefRow {
    /// The ref of the task `task_id`.
    pub(in crate::backends::surreal) fn into_ref(self, task_id: &str) -> Result<TaskRef> {
        TaskRef::from_stored(
            task_id,
            self.part,
            self.source_id,
            self.copy_json.as_deref(),
        )
    }
}

impl TryFrom<&TaskRef> for TaskRefRow {
    type Error = StorageError;

    fn try_from(source: &TaskRef) -> Result<Self> {
        Ok(Self {
            part: i64::from(source.part),
            source_id: source.source_id.clone(),
            copy_json: source.copy_json()?,
        })
    }
}
