use surrealdb::types::SurrealValue;

use apollo_domain::subject::JudgeName;

use crate::dto::{OverdueTask, TiedTask, WaitingTask};
use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;

/// A waiting task, as a page of the clean-up selects it (`task_id` is the
/// record's key). `queued_at` is in nanoseconds.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct FoundWaitingRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) judge: Option<String>,
    pub(in crate::backends::surreal) revision: String,
    pub(in crate::backends::surreal) place: String,
    pub(in crate::backends::surreal) class: String,
    pub(in crate::backends::surreal) queued_at: i64,
    pub(in crate::backends::surreal) attempts: i64,
    pub(in crate::backends::surreal) changes: i64,
    pub(in crate::backends::surreal) pin: Option<String>,
}

impl TryFrom<FoundWaitingRow> for WaitingTask {
    type Error = StorageError;

    fn try_from(row: FoundWaitingRow) -> Result<Self> {
        Ok(Self {
            id: row.task_id,
            kind: row.kind.parse()?,
            judge: row.judge.map(JudgeName::try_from).transpose()?,
            revision: row.revision,
            place: row.place.parse()?,
            class: row.class.parse()?,
            queued_at: row.queued_at,
            attempts: row.attempts.stored()?,
            changes: row.changes,
        })
    }
}

impl TryFrom<FoundWaitingRow> for OverdueTask {
    type Error = StorageError;

    fn try_from(row: FoundWaitingRow) -> Result<Self> {
        Ok(Self::Waiting(row.try_into()?))
    }
}

impl TryFrom<FoundWaitingRow> for TiedTask {
    type Error = StorageError;

    fn try_from(mut row: FoundWaitingRow) -> Result<Self> {
        let pin = row
            .pin
            .take()
            .ok_or_else(|| StorageError::Corrupt("a tie without a name".into()))?;
        Ok(Self {
            task: row.try_into()?,
            pin,
        })
    }
}
