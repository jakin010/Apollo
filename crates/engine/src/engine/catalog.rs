//! The configured models and pipelines, for `ListModels`.

use apollo_config::TriggerConfig;
use apollo_domain::{MediaKind, ModelInput};
use apollo_inference::PipelineConfigExt;

use crate::Engine;
use crate::dto::{Catalog, Gate, ModelInfo, PipelineInfo, PipelineStepInfo, Trigger};
use crate::error::EngineError;
use crate::live::LabelState;

impl Engine {
    /// The configured models (with their labels when known; never read
    /// from disk or downloaded here) and pipelines.
    pub async fn catalog(&self) -> Result<Catalog, EngineError> {
        // One snapshot, for the labels, the config and the workers alike.
        let live = self.live();
        let config = &live.config;
        let models = config
            .models
            .iter()
            .map(|(name, cfg)| {
                let accepts = match cfg.architecture.input() {
                    ModelInput::Text => vec![MediaKind::Text],
                    ModelInput::Image if cfg.video_strategy.is_some() => {
                        vec![MediaKind::Image, MediaKind::Video]
                    }
                    ModelInput::Image => vec![MediaKind::Image],
                };
                let loaded = live.registry.get(name).is_some_and(|h| h.snapshot().loaded);
                let config_revision = live
                    .registry
                    .config_revision(name)
                    .as_deref()
                    .map(str::to_string);
                ModelInfo {
                    architecture: cfg.architecture,
                    repo: cfg.repo.clone(),
                    accepts,
                    output: cfg.architecture.output(),
                    enabled: cfg.enabled,
                    loaded,
                    labels: live
                        .labels
                        .get(name)
                        .map(LabelState::listed)
                        .unwrap_or_default(),
                    trigger: cfg
                        .trigger
                        .as_ref()
                        .map(|TriggerConfig { labels, threshold }| Trigger {
                            labels: labels.clone(),
                            threshold: *threshold,
                        }),
                    video_strategy: cfg.video_strategy.clone(),
                    config_revision,
                    name: name.clone(),
                }
            })
            .collect();

        let pipelines = config
            .pipelines
            .iter()
            .map(|(name, p)| PipelineInfo {
                name: name.clone(),
                revision: p.revision(),
                steps: p
                    .ordered_steps()
                    .into_iter()
                    .map(|step| PipelineStepInfo {
                        models: step.models().to_vec(),
                        input: step.input.clone(),
                        stop_if: step.stop_if.as_ref().zip(step.gate_model()).map(
                            |(stop, model)| Gate {
                                model: model.to_string(),
                                trigger: Trigger {
                                    labels: stop.labels.clone(),
                                    threshold: stop.threshold,
                                },
                            },
                        ),
                    })
                    .collect(),
            })
            .collect();
        Ok(Catalog { models, pipelines })
    }
}
