use surrealdb::types::SurrealValue;

/// The state of a task, beside fields that are read apart.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct StateRow {
    pub(in crate::backends::surreal) state: String,
}
