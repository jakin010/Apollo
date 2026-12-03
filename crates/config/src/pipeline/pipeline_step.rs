use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::pipeline_config::PipelineConfig;
use crate::model::ModelConfig;
use apollo_domain::{ModelInput, OutputKind};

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

    /// The step's `input`, if it has one: a model of an earlier step that
    /// reads text, and only text models in the step to classify it.
    pub(super) fn check_input(
        &self, name: &str, pipeline: &PipelineConfig, models: &BTreeMap<String, ModelConfig>,
        errs: &mut Vec<String>,
    ) {
        let Some(source) = &self.input else {
            return;
        };
        let order = self.order;
        let earlier = pipeline
            .steps
            .iter()
            .any(|s| s.order < order && s.models().iter().any(|m| m == source));
        if !earlier {
            errs.push(format!(
                "pipeline '{name}': step {order} input '{source}' is not a model of an earlier step"
            ));
        } else if models
            .get(source)
            .is_some_and(|m| m.architecture.output() != OutputKind::Text)
        {
            errs.push(format!(
                "pipeline '{name}': step {order} input '{source}' does not read text (use a model like paddleocr_vl)"
            ));
        }
        for model in self.models() {
            if models
                .get(model)
                .is_some_and(|m| m.architecture.input() != ModelInput::Text)
            {
                errs.push(format!(
                    "pipeline '{name}': step {order} classifies the text '{source}' read, but '{model}' is not a text model"
                ));
            }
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
    #[serde(default = "crate::config::defaults::trigger_threshold")]
    pub threshold: f32,
}
