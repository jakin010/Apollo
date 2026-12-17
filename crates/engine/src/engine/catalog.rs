//! The configured models and pipelines, for `ListModels`.

use std::path::PathBuf;

use apollo_config::TriggerConfig;
use apollo_domain::{MediaKind, ModelInput};
use apollo_inference::{ModelConfigExt, ModelFiles, PipelineConfigExt};

use crate::Engine;
use crate::dto::{Catalog, Gate, ModelInfo, PipelineInfo, PipelineStepInfo, Trigger};
use crate::error::EngineError;

impl Engine {
    /// The configured models (with their labels, read without loading or
    /// downloading anything) and pipelines.
    pub async fn catalog(&self) -> Result<Catalog, EngineError> {
        // One snapshot, for the labels, the config and the workers alike.
        let live = self.live();
        let config = live.config.clone();
        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        // Reading the model files or a cached config.json is file I/O.
        let labels = tokio::task::spawn_blocking(move || {
            config
                .models
                .iter()
                .map(|(name, cfg)| {
                    let files = ModelFiles::read(cfg);
                    let labels = cfg.labels(&files, cache_dir.as_deref());
                    (name.clone(), labels.unwrap_or_default())
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;

        let config = &live.config;
        let models = labels
            .into_iter()
            .filter_map(|(name, labels)| {
                let cfg = config.models.get(&name)?;
                let accepts = match cfg.architecture.input() {
                    ModelInput::Text => vec![MediaKind::Text],
                    ModelInput::Image if cfg.video_strategy.is_some() => {
                        vec![MediaKind::Image, MediaKind::Video]
                    }
                    ModelInput::Image => vec![MediaKind::Image],
                };
                let loaded = live
                    .registry
                    .get(&name)
                    .is_some_and(|h| h.snapshot().loaded);
                let config_revision = live
                    .registry
                    .config_revision(&name)
                    .as_deref()
                    .map(str::to_string);
                Some(ModelInfo {
                    architecture: cfg.architecture,
                    repo: cfg.repo.clone(),
                    accepts,
                    output: cfg.architecture.output(),
                    enabled: cfg.enabled,
                    loaded,
                    labels,
                    trigger: cfg
                        .trigger
                        .as_ref()
                        .map(|TriggerConfig { labels, threshold }| Trigger {
                            labels: labels.clone(),
                            threshold: *threshold,
                        }),
                    video_strategy: cfg.video_strategy.clone(),
                    config_revision,
                    name,
                })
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
