use surrealdb::types::{Datetime, SurrealValue, Value};

use apollo_domain::subject::JudgeName;

use crate::dto::{FoundCursor, QueriedLine, WaitingTask};
use crate::error::{Result, StorageError};
use crate::ext::{StoredIntExt, SurrealDatetimeExt};

/// A task of the line, as a look selects it (`key` is the record's key).
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct WaitingRow {
    key: String,
    kind: String,
    judge: Option<String>,
    revision: String,
    queued_at: Datetime,
    attempts: i64,
    changes: i64,
}

/// Where a [`WaitingRow`] stands in its line. It is read on its own, so a row
/// whose other fields can't be read still has its position.
#[derive(SurrealValue)]
struct WaitingAtRow {
    key: String,
    queued_at: Datetime,
}

impl WaitingRow {
    /// The position of `row` in `line`, and the task it holds.
    pub(in crate::backends::surreal) fn read(
        row: Value, line: &QueriedLine,
    ) -> Result<(FoundCursor, Result<WaitingTask>)> {
        let at = WaitingAtRow::from_value(row.clone())?;
        let cursor = FoundCursor::new(at.queued_at.nanos()?, at.key);
        let task = Self::from_value(row)
            .map_err(StorageError::from)
            .and_then(|row| row.into_task(line));
        Ok((cursor, task))
    }

    fn into_task(self, line: &QueriedLine) -> Result<WaitingTask> {
        Ok(WaitingTask {
            id: self.key,
            kind: self.kind.parse()?,
            judge: self.judge.map(JudgeName::try_from).transpose()?,
            revision: self.revision,
            place: line.place.clone(),
            class: line.class,
            queued_at: self.queued_at.nanos()?,
            attempts: self.attempts.stored()?,
            changes: self.changes,
        })
    }
}
