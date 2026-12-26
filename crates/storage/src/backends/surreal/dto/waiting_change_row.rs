use surrealdb::types::SurrealValue;

/// A task that waits, with the count of its changes.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct WaitingChangeRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) changes: i64,
}
