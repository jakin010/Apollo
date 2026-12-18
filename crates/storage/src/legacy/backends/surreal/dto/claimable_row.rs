use surrealdb::types::SurrealValue;

#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct ClaimableRow {
    pub(in crate::legacy::backends::surreal) key: String,
    pub(in crate::legacy::backends::surreal) state: String,
    pub(in crate::legacy::backends::surreal) created_at: i64,
    pub(in crate::legacy::backends::surreal) abandoned_pin: Option<String>,
    pub(in crate::legacy::backends::surreal) pinned_here: bool,
    pub(in crate::legacy::backends::surreal) stale: bool,
}
