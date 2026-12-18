use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct EntombedRow {
    pub(in crate::legacy::backends::surreal) found: bool,
    pub(in crate::legacy::backends::surreal) now: bool,
    pub(in crate::legacy::backends::surreal) inputs: Vec<String>,
    pub(in crate::legacy::backends::surreal) hashes: Vec<String>,
}
