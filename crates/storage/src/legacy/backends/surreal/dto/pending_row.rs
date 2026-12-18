use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct PendingRow {
    pub(in crate::legacy::backends::surreal) task_id: String,
    pub(in crate::legacy::backends::surreal) idx: i64,
}
