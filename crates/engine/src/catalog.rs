//! The configured models and pipelines, for `ListModels`.

use std::path::PathBuf;

use apollo_config::TriggerConfig;
use apollo_domain::{Architecture, Label, MediaKind, ModelInput, OutputKind};
use apollo_inference::{ModelConfigExt, PipelineConfigExt};

use crate::Engine;
use crate::error::EngineError;

/// Everything a client can run.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    /// By name.
    pub models: Vec<ModelInfo>,
    /// By name.
    pub pipelines: Vec<PipelineInfo>,
}

/// One configured model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    pub architecture: Architecture,
    pub repo: String,
    /// Input kinds it accepts: images (and video, with a video strategy), or
    /// text.
    pub accepts: Vec<MediaKind>,
    /// What it gives: scores for its labels, or the text it read.
    pub output: OutputKind,
    pub enabled: bool,
    /// Weights currently in memory.
    pub loaded: bool,
    /// Empty when they cannot be read without downloading the model.
    pub labels: Vec<Label>,
    /// What counts as a trigger (`[models.<l>.trigger]`).
    pub trigger: Option<Trigger>,
    pub video_strategy: Option<String>,
    /// Its config revision (see [`ModelConfigExt::config_revision`]): what
    /// its new results record. `None` when it is disabled, or its files
    /// can't be read.
    pub config_revision: Option<String>,
}

/// One configured pipeline, its steps in run order.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineInfo {
    pub name: String,
    pub steps: Vec<PipelineStepInfo>,
    /// The revision of its definition (see
    /// [`PipelineConfigExt::revision`]): what a task that runs it
    /// now records.
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PipelineStepInfo {
    pub models: Vec<String>,
    /// The earlier model whose text the step classifies, instead of the
    /// item's input.
    pub input: Option<String>,
    /// The step's gate.
    pub stop_if: Option<Gate>,
}

/// Any of `labels` scoring at or above `threshold`.
#[derive(Debug, Clone, PartialEq)]
pub struct Trigger {
    pub labels: Vec<u32>,
    pub threshold: f32,
}

/// A pipeline step's gate: `model`'s output reaching `trigger`.
#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub model: String,
    pub trigger: Trigger,
}

impl Engine {
    /// The configured models (with their labels, read without loading or
    /// downloading anything) and pipelines.
    pub async fn catalog(&self) -> Result<Catalog, EngineError> {
        let config = self.config().clone();
        let cache_dir = config.app.cache_dir.clone().map(PathBuf::from);
        // Reading a taxonomy or a cached config.json is file I/O.
        let labels = tokio::task::spawn_blocking(move || {
            config
                .models
                .iter()
                .map(|(name, cfg)| {
                    let labels = cfg.labels(cache_dir.as_deref());
                    (name.clone(), labels.unwrap_or_default())
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;

        // One snapshot for the config and the revisions its workers have.
        let live = self.live();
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
