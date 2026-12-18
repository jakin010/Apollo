use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct StateCountRow {
    pub(in crate::legacy::backends::surreal) state: String,
    pub(in crate::legacy::backends::surreal) n: i64,
}
