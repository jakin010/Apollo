use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct EntombedRow {
    pub(in crate::backends::surreal) found: bool,
    pub(in crate::backends::surreal) now: bool,
    pub(in crate::backends::surreal) inputs: Vec<String>,
    pub(in crate::backends::surreal) hashes: Vec<String>,
}
