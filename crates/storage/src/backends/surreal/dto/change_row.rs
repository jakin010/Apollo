use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct ChangeRow {
    pub(in crate::backends::surreal) hash: String,
    pub(in crate::backends::surreal) category: i64,
    pub(in crate::backends::surreal) reference: Option<String>,
    pub(in crate::backends::surreal) removed: bool,
    pub(in crate::backends::surreal) version: i64,
}
