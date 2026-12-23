use std::path::Path;

/// What a file named on the command line or in a data file holds, by its
/// extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::cli) enum FileKind {
    Image,
    Video,
    Text,
}

impl FileKind {
    pub(in crate::cli) fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" => Some(Self::Image),
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" => Some(Self::Video),
            "txt" => Some(Self::Text),
            _ => None,
        }
    }
}
