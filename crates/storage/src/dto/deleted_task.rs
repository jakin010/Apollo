use std::path::PathBuf;

/// What [`TaskStore::delete_task`](crate::TaskStore::delete_task) did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeletedTask {
    /// Whether this call deleted anything: `false` when the task was deleted
    /// already (a tombstone is left as it is).
    pub deleted_now: bool,
    /// The files its items read as uploads (the paths of
    /// [`Input::Bytes`](apollo_domain::Input::Bytes) inputs), for the caller
    /// to remove where they are local.
    pub uploads: Vec<PathBuf>,
    /// Result-cache entries removed: content entries and URL hints.
    pub cache_entries: u64,
}
