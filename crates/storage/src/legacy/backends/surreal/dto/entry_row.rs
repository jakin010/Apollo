use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct EntryRow {
    pub(in crate::legacy::backends::surreal) hash: String,
    pub(in crate::legacy::backends::surreal) category: i64,
    pub(in crate::legacy::backends::surreal) reference: Option<String>,
}
