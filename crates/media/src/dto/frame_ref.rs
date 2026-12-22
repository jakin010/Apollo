use apollo_domain::Sample;
use apollo_domain::value::Confirm;

use crate::ext::ConfirmExt;

/// A frame to classify: its ordinal `index` (assigned after cross-step dedupe in
/// [`crate::Planner`]), `timestamp` in seconds, and whether it is a
/// keyframe (chosen by the `iframes` step), which makes it cheap to extract.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameRef {
    pub index: u32,
    pub timestamp: f64,
    pub keyframe: bool,
}

impl FrameRef {
    /// The frame that was classified as `sample`.
    pub fn from_sample(sample: &Sample) -> Self {
        Self {
            index: sample.index,
            timestamp: sample.start,
            keyframe: false,
        }
    }

    /// Whether this frame was sampled to confirm another one.
    pub fn is_confirmation(&self) -> bool {
        Confirm::is_confirmation_frame(self.index)
    }
}
