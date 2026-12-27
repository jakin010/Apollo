use surrealdb::types::SurrealValue;

use crate::dto::FoundCursor;

/// Where a row of the clean-up stands in its read. It is read on its own, so a
/// row whose other fields can't be read still has its position.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct FoundAtRow {
    /// The time the read is sorted by, in nanoseconds.
    pub(in crate::backends::surreal) found_at: i64,
    /// The record's key.
    pub(in crate::backends::surreal) task_id: String,
}

impl From<FoundAtRow> for FoundCursor {
    fn from(row: FoundAtRow) -> Self {
        Self::new(row.found_at, row.task_id)
    }
}
