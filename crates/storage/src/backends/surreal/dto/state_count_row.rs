use surrealdb::types::SurrealValue;

/// How many tasks are in a state.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct StateCountRow {
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) n: i64,
}
