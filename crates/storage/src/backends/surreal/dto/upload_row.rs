use surrealdb::types::SurrealValue;

/// The stored input of a task that reads an upload.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct UploadRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) spec_json: String,
}
