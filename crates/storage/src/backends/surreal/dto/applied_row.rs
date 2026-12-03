use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct AppliedRow {
    pub(in crate::backends::surreal) found: bool,
    pub(in crate::backends::surreal) version: i64,
    pub(in crate::backends::surreal) epoch: String,
    pub(in crate::backends::surreal) changed: i64,
}
