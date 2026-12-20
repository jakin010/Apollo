//! Storage error type.

pub(crate) type Result<T> = std::result::Result<T, StorageError>;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("surrealdb error: {0}")]
    Surreal(String),

    /// [`crate::TaskStore::create_task`]: a task with this id is already stored.
    #[error("task '{0}' already exists")]
    TaskExists(String),

    /// [`crate::store::TaskStore::create_task`]: the owner already has a task
    /// with this `request_id`.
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

    #[error("unsupported backend '{0}' (not implemented in this version)")]
    UnsupportedBackend(String),
}

impl StorageError {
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

impl From<apollo_domain::BlocklistWriteError> for StorageError {
    fn from(e: apollo_domain::BlocklistWriteError) -> Self {
        Self::Invalid(e.to_string())
    }
}

impl From<surrealdb::Error> for StorageError {
    fn from(e: surrealdb::Error) -> Self {
        Self::Surreal(e.to_string())
    }
}
