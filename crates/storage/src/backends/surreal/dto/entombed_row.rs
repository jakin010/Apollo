use surrealdb::types::SurrealValue;

/// What the first step of a task delete found left of the task: its stored
/// input, its results' content hashes, the stored JSON of its text results,
/// and whether any of its data or a judge's copy of it is left.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct EntombedRow {
    pub(in crate::backends::surreal) spec_json: Option<String>,
    pub(in crate::backends::surreal) hashes: Vec<String>,
    pub(in crate::backends::surreal) texts: Vec<String>,
    pub(in crate::backends::surreal) left: bool,
}
