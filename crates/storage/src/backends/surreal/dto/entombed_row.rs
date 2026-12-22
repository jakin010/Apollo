use surrealdb::types::SurrealValue;

/// What the first step of a task delete found: whether the task is stored,
/// whether it was made a tombstone now, its stored input, its results'
/// content hashes, the stored JSON of its text results, and whether any of
/// its data is left.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct EntombedRow {
    pub(in crate::backends::surreal) found: bool,
    pub(in crate::backends::surreal) now: bool,
    pub(in crate::backends::surreal) spec_json: Option<String>,
    pub(in crate::backends::surreal) hashes: Vec<String>,
    pub(in crate::backends::surreal) texts: Vec<String>,
    pub(in crate::backends::surreal) left: bool,
}
