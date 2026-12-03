use serde::{Deserialize, Serialize};

/// One step of a pipeline: its model(s), its position in the order, and an
/// optional gate evaluated once the step finishes.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineStep {
    /// The model label to run, or a list of them to run concurrently (each
    /// must be defined under `[models.*]`).
    pub model: StepModels,
    /// Execution position; steps run in ascending `order`, unique per pipeline.
    pub order: u32,
    /// Classify the text an earlier step's model read (e.g. `input = "ocr"`)
    /// instead of the item's input. The step's models must be text models.
    #[serde(default)]
    pub input: Option<String>,
    /// If set and the gating model's output triggers it (any listed id at or
    /// above the threshold), the pipeline early-exits and later steps are
    /// skipped. Independent of a model's own `[models.<l>.trigger]` (which
    /// governs video frame scans and what its results report as triggered).
    #[serde(default)]
    pub stop_if: Option<StopIf>,
}

impl PipelineStep {
    /// The step's models, in the order written.
    pub fn models(&self) -> &[String] {
        self.model.names()
    }

    /// The model whose output `stop_if` checks: `stop_if.model`, or the step's
    /// only model. `None` without a gate, or when a multi-model step's gate
    /// names none (rejected by validation).
    pub fn gate_model(&self) -> Option<&str> {
        let stop = self.stop_if.as_ref()?;
        match (&stop.model, self.models()) {
            (Some(m), _) => Some(m),
            (None, [only]) => Some(only),
            (None, _) => None,
        }
    }
}

/// A step's `model`: one name or a list.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum StepModels {
    One(String),
    Many(Vec<String>),
}

impl StepModels {
    pub fn names(&self) -> &[String] {
        match self {
            StepModels::One(name) => std::slice::from_ref(name),
            StepModels::Many(names) => names,
        }
    }
}

/// A pipeline step's gate: stop when `model`'s output has any of `labels` at or
/// above `threshold` (on the aggregated result for a video scan).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StopIf {
    /// Whose output is checked; required when the step runs several models.
    #[serde(default)]
    pub model: Option<String>,
    pub labels: Vec<u32>,
    #[serde(default = "crate::defaults::trigger_threshold")]
    pub threshold: f32,
}
