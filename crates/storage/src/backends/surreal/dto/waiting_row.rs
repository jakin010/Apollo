use surrealdb::types::{Datetime, SurrealValue};

use apollo_domain::subject::JudgeName;

use crate::dto::{QueriedLine, WaitingTask};
use crate::error::Result;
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

impl WaitingRow {
    /// The task, which was found in `line`.
    pub(in crate::backends::surreal) fn into_task(self, line: &QueriedLine) -> Result<WaitingTask> {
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
