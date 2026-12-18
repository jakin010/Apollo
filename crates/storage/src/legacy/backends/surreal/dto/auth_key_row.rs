use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct AuthKeyRow {
    pub(in crate::legacy::backends::surreal) public_key: String,
    pub(in crate::legacy::backends::surreal) created_by: Option<String>,
}
