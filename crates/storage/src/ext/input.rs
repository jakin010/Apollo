use std::path::PathBuf;

use apollo_domain::Input;

pub(crate) trait InputExt {
    /// The upload file an item's stored input (`input_json`) reads, if any. An
    /// input that doesn't parse reads none.
    fn stored_upload_path(input_json: &str) -> Option<PathBuf>;
}

impl InputExt for Input {
    fn stored_upload_path(input_json: &str) -> Option<PathBuf> {
        match serde_json::from_str::<Input>(input_json).ok()? {
            Input::Bytes { path, .. } => Some(path),
            _ => None,
        }
    }
}
