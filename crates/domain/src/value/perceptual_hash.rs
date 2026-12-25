use serde::{Deserialize, Serialize};

use crate::ext::ExactNumber;

/// A PDQ hash of an image (upright, EXIF orientation applied) or of a video
/// frame.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PerceptualHash {
    /// 64 lowercase hex digits, as other PDQ tools write them.
    pub hash: String,
    /// The hash's quality, 0–100.
    pub quality: u32,
    /// For a video frame, seconds into the media; 0 for an image.
    #[serde(default, deserialize_with = "ExactNumber::deserialize")]
    pub at: f64,
}
