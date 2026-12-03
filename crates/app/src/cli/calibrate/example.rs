use std::path::{Path, PathBuf};

/// One labelled example: a file and the labels (as written) it shows.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Example {
    pub(super) path: PathBuf,
    pub(super) kind: Kind,
    pub(super) labels: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Image,
    Video,
    Text,
}

impl Kind {
    pub(super) fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" => Some(Self::Image),
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" => Some(Self::Video),
            "txt" => Some(Self::Text),
            _ => None,
        }
    }
}
