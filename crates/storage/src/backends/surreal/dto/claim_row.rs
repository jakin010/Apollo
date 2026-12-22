use surrealdb::types::SurrealValue;

use crate::dto::Claim;
use crate::error::{Result, StorageError};

/// A claimed task, as `claim_task` returns it.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct ClaimRow {
    pub(in crate::backends::surreal) attempts: i64,
    /// Milliseconds, negative once the deadline has passed.
    pub(in crate::backends::surreal) deadline_in: Option<i64>,
}

impl TryFrom<ClaimRow> for Claim {
    type Error = StorageError;

    fn try_from(row: ClaimRow) -> Result<Self> {
        Self::from_stored(row.attempts, row.deadline_in)
    }
}
