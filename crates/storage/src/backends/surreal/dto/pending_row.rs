use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct PendingRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) idx: i64,
}
