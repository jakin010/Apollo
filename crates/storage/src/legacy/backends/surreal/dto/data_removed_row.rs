use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct DataRemovedRow {
    pub(in crate::legacy::backends::surreal) items: i64,
    pub(in crate::legacy::backends::surreal) cached: i64,
}
