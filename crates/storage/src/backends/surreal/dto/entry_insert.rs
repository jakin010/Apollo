use surrealdb::types::SurrealValue;

#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct EntryInsert {
    pub(in crate::backends::surreal) hash: String,
    pub(in crate::backends::surreal) category: i64,
    pub(in crate::backends::surreal) reference: Option<String>,
}
