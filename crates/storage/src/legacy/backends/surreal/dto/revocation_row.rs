use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct RevocationRow {
    pub(in crate::legacy::backends::surreal) kind: String,
    pub(in crate::legacy::backends::surreal) value: String,
}
