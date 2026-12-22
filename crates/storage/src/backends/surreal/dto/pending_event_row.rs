use surrealdb::types::SurrealValue;

use crate::dto::PendingEvent;
use crate::error::{Result, StorageError};

/// An `outbox` record's task and the state it finished in.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct PendingEventRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) state: String,
}

impl TryFrom<PendingEventRow> for PendingEvent {
    type Error = StorageError;

    fn try_from(row: PendingEventRow) -> Result<Self> {
        Ok(Self {
            task_id: row.task_id,
            state: row.state.parse()?,
        })
    }
}
