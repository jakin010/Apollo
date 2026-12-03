use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::Url;
use crate::modality::Modality;

/// A submitted input, tagged by modality. URL-bearing inputs carry a [`Url`]
/// (with optional fallback); `Text` is inline and has neither.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Input {
    Image(Url),
    Video(Url),
    /// Inline content (future).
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

impl Input {
    /// The modality this input represents.
    pub fn modality(&self) -> Modality {
        match self {
            Input::Image(_) => Modality::Image,
            Input::Video(_) => Modality::Video,
            Input::Text(_) => Modality::Text,
            Input::Audio(_) => Modality::Audio,
            Input::Bytes { kind, .. } => match kind {
                MediaKind::Image => Modality::Image,
                MediaKind::Video => Modality::Video,
                MediaKind::Audio => Modality::Audio,
                MediaKind::Text => Modality::Text,
            },
        }
    }
}
