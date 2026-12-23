use surrealdb::types::SurrealValue;

/// A `task_inputs` record.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct TaskInputRow {
    pub(in crate::backends::surreal) spec_json: String,
    pub(in crate::backends::surreal) passthrough_json: Option<String>,
}
