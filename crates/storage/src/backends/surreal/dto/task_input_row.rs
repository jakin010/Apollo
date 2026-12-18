use surrealdb::types::SurrealValue;

use crate::dto::TaskInput;
use crate::error::{Result, StorageError};

/// A `task_inputs` record.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct TaskInputRow {
    pub(in crate::backends::surreal) spec_json: String,
    pub(in crate::backends::surreal) passthrough_json: Option<String>,
}

impl TryFrom<TaskInputRow> for TaskInput {
    type Error = StorageError;

    fn try_from(row: TaskInputRow) -> Result<Self> {
        Self::from_stored(&row.spec_json, row.passthrough_json.as_deref())
    }
}
