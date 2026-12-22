use surrealdb::types::SurrealValue;

/// The passthrough of a `task_inputs` record.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct PassthroughRow {
    pub(in crate::backends::surreal) passthrough_json: Option<String>,
}
