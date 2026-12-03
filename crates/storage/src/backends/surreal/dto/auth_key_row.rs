use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct AuthKeyRow {
    pub(in crate::backends::surreal) public_key: String,
    pub(in crate::backends::surreal) created_by: Option<String>,
}
