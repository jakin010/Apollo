use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct RevocationRow {
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) value: String,
}
