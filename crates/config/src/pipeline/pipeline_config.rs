use serde::{Deserialize, Serialize};

use super::pipeline_step::PipelineStep;

/// `[pipelines.<name>]` — an ordered, gated sequence of models for one input.
/// Steps run in ascending `order`, each step's models concurrently; if a step's
/// optional `stop_if` trigger fires on its gating model's output, the remaining
/// steps are skipped and the task completes normally (firing the task webhook).
/// A step *failure* (inference error) instead fails the whole pipeline, routing
/// the item through the normal retry + dead-letter path.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineConfig {
    pub steps: Vec<PipelineStep>,
}

impl PipelineConfig {
    /// The steps in run order (ascending `order`).
    pub fn ordered_steps(&self) -> Vec<&PipelineStep> {
        let mut steps: Vec<&PipelineStep> = self.steps.iter().collect();
        steps.sort_by_key(|s| s.order);
        steps
    }

    /// Every model of the pipeline, in run order.
    pub fn models(&self) -> Vec<String> {
        self.ordered_steps()
            .into_iter()
            .flat_map(|s| s.models().iter().cloned())
            .collect()
    }
}
