use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct TaskStateRow {
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) owner: Option<String>,
    pub(in crate::backends::surreal) metadata_json: Option<String>,
    pub(in crate::backends::surreal) request_id: Option<String>,
    pub(in crate::backends::surreal) created_at: Option<i64>,
    pub(in crate::backends::surreal) updated_at: Option<i64>,
    pub(in crate::backends::surreal) finished_at: Option<i64>,
}
