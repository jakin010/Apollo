use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::Url;
use crate::model::Modality;

/// A submitted input, tagged by modality. URL-bearing inputs carry a [`Url`]
/// (with optional fallback); `Text` is inline and has neither.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum Input {
    Image(Url),
    Video(Url),
    /// Inline content.
    Text(String),
    /// (future)
    Audio(Url),
    /// Raw content bytes (inline in a request, or streamed via `ClassifyStream`)
    /// staged to a local file. `kind` selects the processing path. The file is
    /// removed once the owning task reaches a terminal state.
    Bytes {
        path: PathBuf,
        kind: MediaKind,
    },
}

/// What kind of media a byte upload is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    /// UTF-8 text.
    Text,
}

impl MediaKind {
    pub fn modality(self) -> Modality {
        match self {
            Self::Image => Modality::Image,
            Self::Video => Modality::Video,
            Self::Audio => Modality::Audio,
            Self::Text => Modality::Text,
        }
    }
}

impl Input {
    /// The modality this input represents.
    pub fn modality(&self) -> Modality {
        match self {
            Input::Image(_) => Modality::Image,
            Input::Video(_) => Modality::Video,
            Input::Text(_) => Modality::Text,
            Input::Audio(_) => Modality::Audio,
            Input::Bytes { kind, .. } => kind.modality(),
        }
    }

    /// Whether a run may read a file of the server that took the input, which
    /// no other server may have: an upload, or a local file as main source or
    /// fallback.
    pub fn reads_local_disk(&self) -> bool {
        match self {
            Input::Bytes { .. } => true,
            Input::Image(url) | Input::Video(url) | Input::Audio(url) => {
                Url::is_local_source(&url.main)
                    || url.fallback.as_deref().is_some_and(Url::is_local_source)
            }
            Input::Text(_) => false,
        }
    }
}

// The text is the caller's: only its size is shown.
impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(url) => f.debug_tuple("Image").field(url).finish(),
            Self::Video(url) => f.debug_tuple("Video").field(url).finish(),
            Self::Text(text) => f
                .debug_tuple("Text")
                .field(&format_args!("{} bytes", text.len()))
                .finish(),
            Self::Audio(url) => f.debug_tuple("Audio").field(url).finish(),
            Self::Bytes { path, kind } => f
                .debug_struct("Bytes")
                .field("path", path)
                .field("kind", kind)
                .finish(),
        }
    }
}
