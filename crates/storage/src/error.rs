//! Storage error type.

use serde_json::error::Category;

pub(crate) type Result<T> = std::result::Result<T, StorageError>;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Db(#[source] sqlx::Error),

    /// The database answered, but a row or a field of it isn't what this Apollo
    /// reads: it is damaged, or a newer Apollo's.
    #[error("a stored row can't be decoded: {0}")]
    Undecodable(String),

    /// What is wrong with a JSON text and where, without serde's own message:
    /// that one can quote the value.
    #[error("serialization error: {0}")]
    Serde(String),

    #[error("surrealdb error: {0}")]
    Surreal(String),

    /// [`crate::TaskStore::create_task`] and
    /// [`crate::TaskStore::store_task`]: a task with this id is already stored.
    #[error("task '{0}' already exists")]
    TaskExists(String),

    /// The same two: the owner already has a task with this `request_id`.
    #[error("request_id `{0}` is already taken by another task")]
    RequestExists(String),

    /// The database didn't answer in time, so it may be unreachable:
    /// connecting at startup, or a client's call (the engine's), within
    /// `[database].timeout`; or a takeover's read, within a lease.
    #[error("the database didn't answer within {0:?}; it may be unreachable")]
    Timeout(std::time::Duration),

    #[error("corrupt stored data: {0}")]
    Corrupt(String),

    #[error("invalid stored state: {0}")]
    State(#[from] apollo_domain::ParseStateError),

    /// [`crate::BlocklistStore::blocklist_apply`]: the list was never created.
    #[error("blocklist '{0}' does not exist")]
    NoSuchList(String),

    /// A write's input was refused before anything was written.
    #[error("invalid input: {0}")]
    Invalid(String),

    /// A write kept conflicting with other instances' writes, through every
    /// retry; nothing was written. Worth retrying later.
    #[error("the write kept conflicting with concurrent writes: {0}")]
    Contended(String),

    /// A newer Apollo has updated the database.
    #[error("the database has form {form}, this Apollo knows {known}")]
    DatabaseTooNew { form: u32, known: u32 },

    /// An update of the database needs every other main stopped.
    #[error(
        "the database can't be updated to form {form} while `{main}` is running; stop it first"
    )]
    DatabaseInUse { form: u32, main: String },

    #[error("unsupported backend '{0}' (not implemented in this version)")]
    UnsupportedBackend(String),
}

impl StorageError {
    /// The stored JSON of the task's `part` ("input") doesn't parse. Serde's
    /// error is left out, as it can quote the stored text.
    pub(crate) fn unreadable(task_id: &str, part: &str) -> Self {
        Self::Corrupt(format!("task `{task_id}`: its stored {part} can't be read"))
    }

    /// The stored id of the subject secret isn't one.
    pub(crate) fn unreadable_subject_secret_id() -> Self {
        Self::Corrupt("the stored id of the subject secret can't be read".into())
    }

    /// This error from reading the task's `part`: JSON that doesn't parse names
    /// both.
    pub(crate) fn while_reading(self, task_id: &str, part: &str) -> Self {
        match self {
            Self::Serde(_) => Self::unreadable(task_id, part),
            other => other,
        }
    }

    /// [`crate::store::TaskStore::set_task_state`] was asked for a terminal
    /// state, which only finishing a task sets.
    pub(crate) fn terminal_state(state: apollo_domain::TaskState) -> Self {
        Self::Invalid(format!(
            "task state `{}` is terminal; only finishing a task sets it",
            state.as_str()
        ))
    }

    /// [`crate::store::TaskStore::finish_task`] was asked for a state a task
    /// doesn't finish in.
    pub(crate) fn not_a_finish(state: apollo_domain::TaskState) -> Self {
        Self::Invalid(format!(
            "a task finishes as `completed`, `failed` or `cancelled`, not `{}`",
            state.as_str()
        ))
    }
}

impl From<sqlx::Error> for StorageError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::ColumnDecode { .. }
            | sqlx::Error::Decode(_)
            | sqlx::Error::ColumnNotFound(_) => Self::Undecodable(e.to_string()),
            other => Self::Db(other),
        }
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(e: serde_json::Error) -> Self {
        let what = match e.classify() {
            Category::Io => "an I/O error",
            Category::Syntax => "invalid JSON syntax",
            Category::Data => "JSON of the wrong shape",
            Category::Eof => "JSON that ends early",
        };
        Self::Serde(format!("{what} at line {} column {}", e.line(), e.column()))
    }
}

impl From<apollo_domain::BlocklistWriteError> for StorageError {
    fn from(e: apollo_domain::BlocklistWriteError) -> Self {
        Self::Invalid(e.to_string())
    }
}

impl From<apollo_domain::task::ParseTaskKindError> for StorageError {
    fn from(e: apollo_domain::task::ParseTaskKindError) -> Self {
        Self::Corrupt(e.to_string())
    }
}

impl From<apollo_domain::task::ParseWorkClassError> for StorageError {
    fn from(e: apollo_domain::task::ParseWorkClassError) -> Self {
        Self::Corrupt(e.to_string())
    }
}

impl From<apollo_domain::place::ParsePlaceError> for StorageError {
    fn from(e: apollo_domain::place::ParsePlaceError) -> Self {
        Self::Corrupt(e.to_string())
    }
}

impl From<apollo_domain::task::ParseRunProfileError> for StorageError {
    fn from(e: apollo_domain::task::ParseRunProfileError) -> Self {
        Self::Corrupt(e.to_string())
    }
}

impl From<apollo_domain::subject::ParseJudgeNameError> for StorageError {
    fn from(e: apollo_domain::subject::ParseJudgeNameError) -> Self {
        Self::Corrupt(e.to_string())
    }
}

impl From<surrealdb::Error> for StorageError {
    fn from(e: surrealdb::Error) -> Self {
        Self::Surreal(e.to_string())
    }
}
