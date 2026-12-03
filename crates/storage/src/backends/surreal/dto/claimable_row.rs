use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct ClaimableRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) created_at: i64,
    pub(in crate::backends::surreal) abandoned_pin: Option<String>,
    pub(in crate::backends::surreal) pinned_here: bool,
    pub(in crate::backends::surreal) stale: bool,
}
