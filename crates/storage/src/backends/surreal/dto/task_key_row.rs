use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct TaskKeyRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) created_at: i64,
}
