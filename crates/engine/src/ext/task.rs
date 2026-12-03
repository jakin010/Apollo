use std::path::PathBuf;

use apollo_domain::{Input, Task};

pub(crate) trait TaskExt {
    /// Whether the task reads something only the node that accepted it can see:
    /// an upload, or a local file.
    fn pinned_input(&self) -> bool;

    /// The upload files the task's items read.
    fn upload_paths(&self) -> impl Iterator<Item = PathBuf> + '_;
}

impl TaskExt for Task {
    fn pinned_input(&self) -> bool {
        self.items.iter().any(|item| match &item.input {
            Input::Bytes { .. } => true,
            Input::Image(url) | Input::Video(url) | Input::Audio(url) => {
                apollo_media::LocalMedia::is_local_source(&url.main)
                    || url
                        .fallback
                        .as_deref()
                        .is_some_and(apollo_media::LocalMedia::is_local_source)
            }
            Input::Text(_) => false,
        })
    }

    fn upload_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.items.iter().filter_map(|item| match &item.input {
            Input::Bytes { path, .. } => Some(path.clone()),
            _ => None,
        })
    }
}
