use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct DataRemovedRow {
    pub(in crate::backends::surreal) items: i64,
    pub(in crate::backends::surreal) cached: i64,
}
