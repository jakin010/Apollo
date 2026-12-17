use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::pipeline_step::PipelineStep;
use crate::model::{LabelMap, ModelConfig};
use apollo_domain::OutputKind;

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

    /// Collect the pipeline's problems; `configured` is every model defined,
    /// `labels` the labels of those that set `id2label` or `labels_file`.
    pub(crate) fn validate(
        &self, name: &str, configured: &BTreeMap<String, ModelConfig>,
        labels: &BTreeMap<String, LabelMap>, errs: &mut Vec<String>,
    ) {
        if self.steps.is_empty() {
            errs.push(format!("pipeline '{name}': has no steps"));
        }
        let mut orders = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for step in &self.steps {
            let models = step.models();
            if models.is_empty() {
                errs.push(format!(
                    "pipeline '{name}': step {} lists no models",
                    step.order
                ));
            }
            for model in models {
                if !configured.contains_key(model) {
                    errs.push(format!(
                        "pipeline '{name}': step references unknown model '{model}'"
                    ));
                }
                if !seen.insert(model.as_str()) {
                    errs.push(format!(
                        "pipeline '{name}': model '{model}' appears in more than one step"
                    ));
                }
            }
            if !orders.insert(step.order) {
                errs.push(format!(
                    "pipeline '{name}': duplicate step order {}",
                    step.order
                ));
            }
            step.check_input(name, self, configured, errs);
            if let Some(gate) = step.gate_model()
                && configured
                    .get(gate)
                    .is_some_and(|m| m.architecture.output() == OutputKind::Text)
            {
                errs.push(format!(
                    "pipeline '{name}': step {} stop_if checks '{gate}', which reads text and has no labels; gate on a step that classifies its text",
                    step.order
                ));
            }
            if let Some(stop) = &step.stop_if {
                if stop.labels.is_empty() {
                    errs.push(format!(
                        "pipeline '{name}': step {} stop_if needs at least one label id",
                        step.order
                    ));
                }
                match &stop.model {
                    Some(m) if !models.contains(m) => errs.push(format!(
                        "pipeline '{name}': step {} stop_if.model '{m}' is not one of the step's models",
                        step.order
                    )),
                    None if models.len() > 1 => errs.push(format!(
                        "pipeline '{name}': step {} runs several models, so stop_if.model must name the one to check",
                        step.order
                    )),
                    _ => {}
                }
                // Labels from Hugging Face aren't known yet, so only
                // configured ones are checked.
                if let Some(gate) = step.gate_model()
                    && models.iter().any(|m| m == gate)
                    && let Some(known) = labels.get(gate)
                {
                    let source = if configured.get(gate).is_some_and(|m| m.id2label.is_some()) {
                        "`id2label`"
                    } else {
                        "`labels_file`"
                    };
                    for &id in stop.labels.iter().filter(|&&id| !known.contains(id)) {
                        errs.push(format!(
                            "pipeline '{name}': step {} stop_if label id {id} is not one of the labels of model '{gate}' (ids 0 to {} in {source})",
                            step.order,
                            known.len() - 1
                        ));
                    }
                }
            }
        }
    }
}
