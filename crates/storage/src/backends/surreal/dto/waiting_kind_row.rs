use surrealdb::types::SurrealValue;

/// What some waiting tasks need, as `waiting_kinds` groups them.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct WaitingKindRow {
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) judge: Option<String>,
    pub(in crate::backends::surreal) revision: String,
}
