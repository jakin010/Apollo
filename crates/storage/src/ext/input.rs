use std::path::PathBuf;

use apollo_domain::Input;

pub(crate) trait InputExt {
    /// The upload file an item's stored input (`input_json`) reads, if any. An
    /// input that doesn't parse reads none.
    fn stored_upload_path(input_json: &str) -> Option<PathBuf>;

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

    fn stored_reads_local_disk(spec_json: &str) -> bool {
        serde_json::from_str::<Input>(spec_json).is_ok_and(|input| input.reads_local_disk())
    }
}
