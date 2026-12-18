use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct TaskStateRow {
    pub(in crate::legacy::backends::surreal) state: String,
    pub(in crate::legacy::backends::surreal) owner: Option<String>,
    pub(in crate::legacy::backends::surreal) metadata_json: Option<String>,
    pub(in crate::legacy::backends::surreal) request_id: Option<String>,
    pub(in crate::legacy::backends::surreal) created_at: Option<i64>,
    pub(in crate::legacy::backends::surreal) updated_at: Option<i64>,
    pub(in crate::legacy::backends::surreal) finished_at: Option<i64>,
}
