//! Loaded-model registry and submission validation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use apollo_config::{Config, ModelConfig};
use apollo_domain::{Input, Modality, ModelInput};

use crate::blocklist;
use crate::error::EngineError;
use crate::metrics::Metrics;
use crate::worker::{Loader, ModelHandle, WorkerSpec, spawn_worker};

/// Holds one worker per enabled model, keyed by label.
pub(crate) struct Registry {
    workers: HashMap<String, Worker>,
}

struct Worker {
    handle: Arc<ModelHandle>,
    /// What the worker was built from; a reload keeps the worker while this
    /// is unchanged.
    key: LoadKey,
    /// The key its results are cached under (see
    /// [`apollo_inference::output_fingerprint`]); `None` when its results
    /// aren't cached (its files couldn't be read, or its `pdq` list is in the
    /// database). Not part of [`LoadKey`] on purpose: a change of
    /// strategy or `trigger` keeps the loaded model, not its cached results.
    fingerprint: Option<Arc<str>>,
    /// Its config revision, recorded with each of its results (see
    /// [`apollo_inference::config_revision`]); `None` when its files couldn't
    /// be read.
    config_revision: Option<Arc<str>>,
}

/// The parts of a model's config (and the files it reads: a taxonomy, a hash
/// list) its loaded state depends on. Fields read per use — `timeout`,
/// `priority`, `max_pending`, `video_strategy`, `trigger` — are left out,
/// so changing them keeps the loaded model.
#[derive(PartialEq)]
struct LoadKey {
    config: ModelConfig,
    /// The worker loads from these, so it uses what was validated.
    files: apollo_inference::ModelFiles,
}

impl LoadKey {
    fn of(model: &ModelConfig) -> Self {
        let mut config = model.clone();
        config.timeout = 0;
        config.priority = 0;
        config.max_pending = 0;
        config.video_strategy = None;
        config.trigger = None;
        Self {
            config,
            files: apollo_inference::ModelFiles::read(model),
        }
    }
}

/// How a rebuild treated each model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryChanges {
    /// New (or newly enabled) models: a new worker.
    pub added: Vec<String>,
    /// Models whose weights depend on something that changed: a new worker,
    /// which loads on first use.
    pub reloaded: Vec<String>,
    /// Models kept as they were, loaded weights included.
    pub kept: Vec<String>,
    /// Removed (or disabled) models. Their workers finish the work they have,
    /// then exit.
    pub removed: Vec<String>,
}

/// What a worker is built with besides the model's config.
pub(crate) struct WorkerEnv<'a> {
    pub(crate) kind: apollo_inference::DeviceKind,
    pub(crate) cache_dir: Option<&'a PathBuf>,
    /// Idle-unload timeout in milliseconds, shared so a reload changes it for
    /// every worker.
    pub(crate) idle_ms: &'a Arc<AtomicU64>,
    pub(crate) metrics: &'a Metrics,
    /// Woken as a pinned model's worker finishes its first load attempt.
    pub(crate) preloaded: &'a Arc<tokio::sync::Notify>,
    pub(crate) load_hook: Option<&'a crate::LoadHook>,
}

impl Registry {
    /// A worker per enabled model, each with its own `kind` device (never a
    /// shared one — see [`apollo_inference::open_device`]). With `previous`,
    /// workers whose [`LoadKey`] is unchanged are carried over.
    pub(crate) fn build(
        config: &Config,
        env: &WorkerEnv<'_>,
        previous: Option<&Registry>,
    ) -> (Self, RegistryChanges) {
        let mut changes = RegistryChanges::default();
        let mut workers = HashMap::new();
        for (label, model) in &config.models {
            if !model.enabled {
                continue;
            }
            let key = LoadKey::of(model);
            let strategy = model
                .video_strategy
                .as_deref()
                .and_then(|s| config.strategies.get(s));
            let fingerprint: Option<Arc<str>> =
                apollo_inference::output_fingerprint(model, &key.files, strategy, env.kind)
                    .map(Arc::from);
            let config_revision: Option<Arc<str>> =
                apollo_inference::config_revision(model, &key.files, strategy).map(Arc::from);
            let old = previous.and_then(|p| p.workers.get(label));
            if old.is_none_or(|w| w.fingerprint != fingerprint) {
                tracing::info!(
                    model = %label,
                    fingerprint = fingerprint.as_deref().unwrap_or(if blocklist::database_list(model).is_some() {
                        "none (its list is in the database, which changes under it)"
                    } else {
                        "none (its files can't be read)"
                    }),
                    "result cache key"
                );
            }
            match old {
                Some(w) if w.key == key => {
                    changes.kept.push(label.clone());
                    workers.insert(
                        label.clone(),
                        Worker {
                            handle: Arc::clone(&w.handle),
                            key,
                            fingerprint,
                            config_revision,
                        },
                    );
                    continue;
                }
                Some(_) => changes.reloaded.push(label.clone()),
                None => changes.added.push(label.clone()),
            }
            let handle = spawn(label, model, &key.files, env);
            workers.insert(
                label.clone(),
                Worker {
                    handle: Arc::new(handle),
                    key,
                    fingerprint,
                    config_revision,
                },
            );
        }
        if let Some(previous) = previous {
            changes.removed = previous
                .workers
                .keys()
                .filter(|label| !workers.contains_key(*label))
                .cloned()
                .collect();
            changes.removed.sort();
        }
        (Self { workers }, changes)
    }

    pub(crate) fn get(&self, label: &str) -> Option<Arc<ModelHandle>> {
        self.workers.get(label).map(|w| Arc::clone(&w.handle))
    }

    /// Whether every pinned model has made its first load attempt.
    pub(crate) fn preloads_attempted(&self) -> bool {
        self.workers.values().all(|w| w.handle.preload_attempted())
    }

    /// The key `label`'s results are cached under; `None` when it has no
    /// worker, or its results aren't cached.
    pub(crate) fn fingerprint(&self, label: &str) -> Option<Arc<str>> {
        self.workers.get(label).and_then(|w| w.fingerprint.clone())
    }

    /// `label`'s config revision; `None` when it has no worker (it isn't
    /// configured, or is disabled), or its files couldn't be read.
    pub(crate) fn config_revision(&self, label: &str) -> Option<Arc<str>> {
        self.workers
            .get(label)
            .and_then(|w| w.config_revision.clone())
    }

    /// Validate one item's input against its requested models. Rejects unknown or
    /// disabled models and modality/architecture mismatches, so a bad request is
    /// refused synchronously before anything is queued.
    pub(crate) fn validate_item(
        &self,
        config: &Config,
        input: &Input,
        models: &[String],
    ) -> Result<(), EngineError> {
        if models.is_empty() {
            return Err(EngineError::Incompatible("item specifies no models".into()));
        }
        let modality = input.modality();
        for label in models {
            let model = enabled_model(config, label)?;
            // Image models take images, and video as a per-frame scan (with a
            // configured video_strategy); text models take text.
            let takes = model.architecture.input();
            let kind = match takes {
                ModelInput::Image => "an image",
                ModelInput::Text => "a text",
            };
            match (modality, takes) {
                (Modality::Image, ModelInput::Image) | (Modality::Text, ModelInput::Text) => {}
                (Modality::Video, ModelInput::Image) => match &model.video_strategy {
                    Some(s) if config.strategies.contains_key(s) => {}
                    Some(s) => {
                        return Err(EngineError::Config(format!(
                            "model '{label}' references unknown strategy '{s}'"
                        )));
                    }
                    None => {
                        return Err(EngineError::Incompatible(format!(
                            "model '{label}' needs a video_strategy to accept video input"
                        )));
                    }
                },
                (Modality::Audio, _) => {
                    return Err(EngineError::Incompatible(
                        "audio input is not supported yet".into(),
                    ));
                }
                (Modality::Image | Modality::Video | Modality::Text, _) => {
                    let given = format!("{modality:?}").to_lowercase();
                    return Err(EngineError::Incompatible(format!(
                        "model '{label}' is {kind} model and does not take {given} input"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Check models that classify text an earlier pipeline step read (a
    /// step's `input`) rather than the item's input: known and enabled.
    /// That they are text models, reading the text of a model that reads
    /// text, is checked when the config is loaded.
    pub(crate) fn validate_text_steps(
        &self,
        config: &Config,
        models: &[String],
    ) -> Result<(), EngineError> {
        for label in models {
            enabled_model(config, label)?;
        }
        Ok(())
    }
}

/// The config of model `label`, when it is defined and enabled.
fn enabled_model<'a>(config: &'a Config, label: &str) -> Result<&'a ModelConfig, EngineError> {
    let Some(model) = config.models.get(label) else {
        return Err(EngineError::UnknownModel(label.to_string()));
    };
    if !model.enabled {
        return Err(EngineError::Incompatible(format!(
            "model '{label}' is disabled"
        )));
    }
    Ok(model)
}

fn spawn(
    label: &str,
    model: &ModelConfig,
    files: &apollo_inference::ModelFiles,
    env: &WorkerEnv<'_>,
) -> ModelHandle {
    let cfg = model.clone();
    let files = files.clone();
    let dev = apollo_inference::open_device(env.kind);
    let dir = env.cache_dir.cloned();
    let hook = env.load_hook.cloned();
    let name = label.to_string();
    let loader: Loader = Box::new(move || {
        if let Some(hook) = &hook {
            hook(&name);
        }
        apollo_inference::load(&cfg, &files, &dev, dir.as_deref()).map_err(|e| e.to_string())
    });
    let spec = WorkerSpec {
        name: label.to_string(),
        batch: model.max_concurrent.max(1) as usize,
        keep_in_memory: model.keep_in_memory,
        idle_ms: Arc::clone(env.idle_ms),
        metrics: env.metrics.model(label),
        preloaded: Arc::clone(env.preloaded),
    };
    let handle = spawn_worker(spec, loader);
    tracing::info!(model = %label, repo = %model.repo, "model worker started");
    handle
}
