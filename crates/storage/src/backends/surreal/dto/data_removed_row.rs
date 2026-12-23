use surrealdb::types::SurrealValue;

/// What the second step of a task delete removed: the task's own records
/// and the copies judges had of it, and cache entries.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct DataRemovedRow {
    pub(in crate::backends::surreal) records: i64,
    pub(in crate::backends::surreal) cached: i64,
}
