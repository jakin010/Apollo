use std::path::PathBuf;

use apollo_domain::Input;

use crate::error::{Result, StorageError};

pub(crate) trait InputExt {
    /// The upload file an item's stored input (`input_json`) reads, if any. An
    /// input that doesn't parse reads none.
    fn stored_upload_path(input_json: &str) -> Option<PathBuf>;

    /// The upload file the task `task_id` reads, whose stored `spec_json` is
    /// that of an upload.
    fn stored_upload(task_id: &str, spec_json: &str) -> Result<PathBuf>;

    /// [`Input::reads_local_disk`] of a task's stored `spec_json`. A subject
    /// and what doesn't parse read nothing.
    fn stored_reads_local_disk(spec_json: &str) -> bool;
}

impl InputExt for Input {
    fn stored_upload_path(input_json: &str) -> Option<PathBuf> {
        match serde_json::from_str::<Input>(input_json).ok()? {
            Input::Bytes { path, .. } => Some(path),
            _ => None,
        }
    }

    fn stored_upload(task_id: &str, spec_json: &str) -> Result<PathBuf> {
        Self::stored_upload_path(spec_json)
            .ok_or_else(|| StorageError::unreadable(task_id, "input"))
    }

    fn stored_reads_local_disk(spec_json: &str) -> bool {
        serde_json::from_str::<Input>(spec_json).is_ok_and(|input| input.reads_local_disk())
    }
}
