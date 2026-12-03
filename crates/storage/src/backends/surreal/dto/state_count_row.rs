use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct StateCountRow {
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) n: i64,
}
