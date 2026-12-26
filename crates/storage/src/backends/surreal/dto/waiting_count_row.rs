use surrealdb::types::SurrealValue;

/// What waits in one line.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct WaitingCountRow {
    pub(in crate::backends::surreal) place: String,
    pub(in crate::backends::surreal) class: String,
    pub(in crate::backends::surreal) tasks: i64,
    pub(in crate::backends::surreal) judge_tasks: i64,
    pub(in crate::backends::surreal) oldest_age_ms: i64,
}
