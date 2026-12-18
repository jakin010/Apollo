use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct RemovedRow {
    pub(in crate::legacy::backends::surreal) found: bool,
    pub(in crate::legacy::backends::surreal) version: i64,
    pub(in crate::legacy::backends::surreal) epoch: String,
    pub(in crate::legacy::backends::surreal) hashes: Vec<String>,
}
