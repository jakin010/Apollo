use std::path::PathBuf;

/// What [`TaskStore::delete_task`](crate::TaskStore::delete_task) did. The
/// tombstone it leaves holds no unkeyed hash of the task's content, no error and
/// no `threshold_version`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeletedTask {
    /// Whether this call deleted anything: `false` when the task was deleted
    /// already and none of its data, nor a judge's copy of it, was left.
    pub deleted_now: bool,
    /// The files its items read as uploads (the paths of
    /// [`Input::Bytes`](apollo_domain::Input::Bytes) inputs), for the caller
    /// to remove where they are local.
    pub uploads: Vec<PathBuf>,
    /// Result-cache entries removed: content entries and URL hints, those of
    /// a subject's texts and of the texts read from a video's frames among
    /// them.
    pub cache_entries: u64,
}
