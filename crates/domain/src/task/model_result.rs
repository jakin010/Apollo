use serde::{Deserialize, Serialize};

use super::{ModelState, TaskError};
use crate::result::ModelOutput;

/// Result of running one model on one input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelResult {
    pub state: ModelState,
    /// Present only when `state == ModelState::Done`.
    pub output: Option<ModelOutput>,
    /// Present only when `state == ModelState::Failed`.
    pub error: Option<TaskError>,
    /// The label ids the model's trigger fired on for this input, sorted and
    /// distinct: worked out by the engine when the model ran, with the config
    /// it ran with, so a later change of the trigger leaves it as it was.
    /// Empty when it did not fire, and unless `state == ModelState::Done`.
    #[serde(default)]
    pub triggered_labels: Vec<u32>,
    /// From a `pdq` model, when `state == ModelState::Done`: no usable hash
    /// could be made of the input (an image below `min_quality`, or a video
    /// none of whose sampled frames reached it), so it matched nothing
    /// because it could not be checked.
    #[serde(default)]
    pub low_quality: bool,
    /// The model's config revision (`cfg1:<sha-256 hex>`, see
    /// `apollo_inference::ModelConfigExt::config_revision`) in the config the
    /// run used: recorded when the result is written, when `state` is
    /// `ModelState::Done`, or `ModelState::Failed` from the model's own run.
    /// `None` otherwise, and on results from before it was recorded.
    #[serde(default)]
    pub config_revision: Option<String>,
}

impl ModelResult {
    fn of(state: ModelState, output: Option<ModelOutput>, error: Option<TaskError>) -> Self {
        Self {
            state,
            output,
            error,
            triggered_labels: Vec::new(),
            low_quality: false,
            config_revision: None,
        }
    }

    pub fn queued() -> Self {
        Self::of(ModelState::Queued, None, None)
    }

    pub fn processing() -> Self {
        Self::of(ModelState::Processing, None, None)
    }

    /// Done, with nothing triggered; the engine sets
    /// [`ModelResult::triggered_labels`] and [`ModelResult::low_quality`].
    pub fn done(output: ModelOutput) -> Self {
        Self::of(ModelState::Done, Some(output), None)
    }

    pub fn failed(error: TaskError) -> Self {
        Self::of(ModelState::Failed, None, Some(error))
    }

    pub fn skipped() -> Self {
        Self::of(ModelState::Skipped, None, None)
    }

    /// Whether the model's trigger fired on this input.
    pub fn triggered(&self) -> bool {
        !self.triggered_labels.is_empty()
    }
}
