use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct TaskKeyRow {
    pub(in crate::legacy::backends::surreal) key: String,
    pub(in crate::legacy::backends::surreal) created_at: i64,
}
