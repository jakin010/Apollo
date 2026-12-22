use surrealdb::types::SurrealValue;

use apollo_domain::task::{RunProfile, Task, TaskKind, WorkClass};
use apollo_domain::{TaskError, TaskState};

use crate::error::{Result, StorageError};
use crate::ext::{StoredIntExt, TaskErrorExt, TaskExt};

/// The fields of a `tasks` record a [`Task`] is read from (`key` is the
/// record's key).
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct TaskRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) owner: Option<String>,
    pub(in crate::backends::surreal) request_id: Option<String>,
    pub(in crate::backends::surreal) request_hash: Option<String>,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) revision: String,
    pub(in crate::backends::surreal) profile: String,
    pub(in crate::backends::surreal) metadata_json: Option<String>,
    pub(in crate::backends::surreal) attempts: i64,
    pub(in crate::backends::surreal) error: Option<String>,
    pub(in crate::backends::surreal) threshold_version: Option<i64>,
    pub(in crate::backends::surreal) created_at: i64,
    pub(in crate::backends::surreal) updated_at: i64,
    pub(in crate::backends::surreal) finished_at: Option<i64>,
}

impl TaskRow {
    /// The fields to select, in SurrealQL.
    pub(in crate::backends::surreal) const FIELDS: &str = "key, kind, owner, request_id,
        request_hash, state, revision, profile, metadata_json, attempts, error,
        threshold_version, created_at, updated_at, finished_at";
}

/// The task without its results.
impl TryFrom<TaskRow> for Task {
    type Error = StorageError;

    fn try_from(row: TaskRow) -> Result<Self> {
        Ok(Self {
            kind: row
                .kind
                .parse::<TaskKind>()
                .map_err(|e| StorageError::Corrupt(e.to_string()))?,
            state: row.state.parse::<TaskState>()?,
            owner: row.owner,
            request_id: row.request_id,
            request_hash: row.request_hash,
            revision: row.revision,
            profile: row
                .profile
                .parse::<RunProfile>()
                .map_err(|e| StorageError::Corrupt(e.to_string()))?,
            class: WorkClass::Interactive,
            judge: None,
            deadline_at: None,
            metadata: Task::metadata_from_stored(&row.key, row.metadata_json.as_deref())?,
            results: Vec::new(),
            field_names: Vec::new(),
            judgement: None,
            stopped_by: None,
            threshold_version: row.threshold_version.map(i64::stored).transpose()?,
            error: row.error.map(TaskError::from_stored),
            attempts: row.attempts.stored()?,
            created_at: row.created_at,
            updated_at: row.updated_at,
            finished_at: row.finished_at,
            id: row.key,
        })
    }
}
