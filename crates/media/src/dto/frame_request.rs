use crate::dto::FrameRef;

/// A frame to extract.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRequest {
    /// Seconds from the start of the video (relative to its start time).
    pub timestamp: f64,
    /// The target is a keyframe, so it can be reached decoding keyframes only.
    pub keyframe: bool,
}

impl From<&FrameRef> for FrameRequest {
    fn from(frame: &FrameRef) -> Self {
        Self {
            timestamp: frame.timestamp,
            keyframe: frame.keyframe,
        }
    }
}
