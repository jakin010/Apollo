use apollo_config::{PipelineConfig, PipelineStep, StopIf};

use crate::model::fingerprint::{REVISION_VERSION, digest, prune};

/// The revision of a configured pipeline.
pub trait PipelineConfigExt {
    /// The revision of a pipeline's definition: `pl<REVISION_VERSION>:<sha-256
    /// hex>` of its steps in run order, each with its models, the model whose
    /// text it classifies (`input`) and its gate (`stop_if`, naming the model it
    /// checks). Not the step numbers (only their order counts), nor the order
    /// models of a step are written in (they run together), nor the models' own
    /// settings (each result carries its model's
    /// [`config_revision`](crate::ModelConfigExt::config_revision)).
    fn revision(&self) -> String;
}

impl PipelineConfigExt for PipelineConfig {
    fn revision(&self) -> String {
        // Every field, so a new one can't be added without deciding whether it
        // changes what the pipeline does.
        let PipelineConfig { steps: _ } = self;
        let steps: Vec<serde_json::Value> = self
            .ordered_steps()
            .into_iter()
            .map(|step| {
                // `model` counts through `models()` (normalised), `order` through
                // the run order of `ordered_steps`.
                let PipelineStep {
                    model: _,
                    order: _,
                    input,
                    stop_if,
                } = step;
                let mut models = step.models().to_vec();
                models.sort();
                models.dedup();
                let stop_if = stop_if.as_ref().map(|stop| {
                    // `model` counts through `gate_model()` (resolved).
                    let StopIf {
                        model: _,
                        labels,
                        threshold,
                    } = stop;
                    let mut labels = labels.clone();
                    labels.sort_unstable();
                    labels.dedup();
                    serde_json::json!({
                        "model": step.gate_model(),
                        "labels": labels,
                        "threshold": threshold,
                    })
                });
                serde_json::json!({
                    "models": models,
                    "input": input,
                    "stop_if": stop_if,
                })
            })
            .collect();
        let mut v = serde_json::json!({ "steps": steps });
        prune(&mut v);
        let serde_json::Value::Object(map) = v else {
            unreachable!("built as an object")
        };
        format!("pl{REVISION_VERSION}:{}", digest(map))
    }
}
