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

impl ModelOutput {
    /// Whether a model output trips a stop condition: any of `labels` scoring at or
    /// above `threshold` (checked on the aggregated result for a video scan).
    pub fn triggers(&self, labels: &[u32], threshold: f32) -> bool {
        let class = match self {
            Self::Classification(c) => c,
            Self::Scan(scan) => &scan.aggregated,
            // No labels (validation keeps gates off models that read text).
            Self::Text(_) => return false,
        };
        class.triggered(labels, threshold)
    }
}
