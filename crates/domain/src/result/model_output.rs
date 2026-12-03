use serde::{Deserialize, Serialize};

use super::{Classification, Scan, TextOutput};

/// The output of a completed model run — the API `oneof`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ModelOutput {
    /// Image input, or a whole-clip video-classifier.
    Classification(Classification),
    /// An image-classifier run over a video.
    #[serde(alias = "FrameScan")]
    Scan(Scan),
    /// Text a model read (OCR).
    Text(TextOutput),
}
