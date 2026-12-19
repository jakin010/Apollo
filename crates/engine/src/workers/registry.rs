//! The new engine's workers, one per enabled model, each on its own device.

use std::collections::HashMap;
use std::sync::Arc;

use candle_core::Device;

use apollo_config::{Config, ModelConfig};
use apollo_inference::{LoadedModel, ModelConfigExt, ModelFiles};

use super::{Loader, ModelHandle, ResolvedDevice, WorkerSpec};
use crate::dto::RegistryChanges;
use crate::error::EngineError;
use crate::live::WorkerEnv;

/// One worker per enabled model, by label.
pub(crate) struct Registry {
    workers: HashMap<String, Registered>,
}

struct Registered {
    handle: Arc<ModelHandle>,
    /// What the worker was built from; a rebuild keeps the worker while this
    /// is unchanged.
    key: LoadKey,
    /// The key its results are cached under ([`ModelConfigExt::sr1`]), from
    /// the numerics of the device the worker opened.
    sr1: Option<Arc<str>>,
    /// The revision reported with its results ([`ModelConfigExt::mr1`]).
    mr1: Option<Arc<str>>,
}

/// What a worker's loaded state depends on: the model's config without the
/// fields read per use (`timeout`, `priority`, `max_pending`,
/// `video_strategy`, `trigger`), the files it loads from, and its device.
#[derive(PartialEq)]
struct LoadKey {
    config: ModelConfig,
    files: ModelFiles,
    device: ResolvedDevice,
}

impl LoadKey {
    fn new(model: &ModelConfig, files: ModelFiles, device: ResolvedDevice) -> Self {
        let mut config = model.clone();
        config.timeout = 0;
        config.priority = 0;
        config.max_pending = 0;
        config.video_strategy = None;
        config.trigger = None;
        Self {
            config,
            files,
            device,
        }
    }

    fn spawn(
        &self, label: &str, model: &ModelConfig, env: &WorkerEnv<'_>,
    ) -> Result<ModelHandle, EngineError> {
        let config = model.clone();
        let files = self.files.clone();
        let cache_dir = env.cache_dir.cloned();
        let hook = env.load_hook.cloned();
        let name = label.to_string();
        let loader: Loader = Box::new(move |device: &Device| {
            if let Some(hook) = &hook {
                hook(&name);
            }
            // A `path` model loads only the files its `sr1` and `mr1` were
            // hashed from.
            files
                .check_unchanged(&name, &config)
                .map_err(|e| e.to_string())?;
            LoadedModel::load(&config, &files, device, cache_dir.as_deref())
                .map_err(|e| e.to_string())
        });
        let spec = WorkerSpec {
            name: label.to_string(),
            architecture: model.architecture,
            device: self.device,
            batch: model.max_concurrent.max(1) as usize,
            keep_in_memory: model.keep_in_memory,
            preload: false,
            idle_ms: Arc::clone(env.idle_ms),
            metrics: env.metrics.model(label),
            preloaded: Arc::clone(env.preloaded),
        };
        let handle = ModelHandle::spawn(spec, loader)?;
        match &model.path {
            Some(path) => tracing::debug!(
                model = %label, device = %self.device.spec, path = %path,
                "new-engine model worker started"
            ),
            None => tracing::debug!(
                model = %label, device = %self.device.spec,
                "new-engine model worker started"
            ),
        }
        Ok(handle)
    }
}

impl Registry {
    /// A worker per enabled model of `config`, on the model's own `device`,
    /// else `[app].device` (which a pdq model ignores), loading from the
    /// model's `files`. Each worker opens its own handle of its device, with
    /// no fallback: a device that doesn't open, or that the device table
    /// refuses, is an error naming the model, the device and where it came
    /// from. With `previous`, a worker whose [`LoadKey`] is unchanged is kept
    /// with its device and numerics, and only the others are rebuilt; a
    /// device error refuses the whole build, so `previous` stays as it was.
    ///
    /// Pinned models are not preloaded: until the new engine replaces the
    /// legacy one, the legacy workers serve and preload them.
    pub(crate) fn build(
        config: &Config, files: &HashMap<String, ModelFiles>, env: &WorkerEnv<'_>,
        previous: Option<&Registry>,
    ) -> Result<(Self, RegistryChanges), EngineError> {
        let mut changes = RegistryChanges::default();
        let mut workers = HashMap::new();
        for (label, model) in config.models.iter().filter(|(_, model)| model.enabled) {
            let device = ResolvedDevice::new(label, model, config.app.device)?;
            let files = files
                .get(label)
                .cloned()
                .unwrap_or_else(|| ModelFiles::read(model));
            let key = LoadKey::new(model, files, device);
            let handle = match previous.and_then(|p| p.workers.get(label)) {
                Some(old) if old.key == key => {
                    changes.kept.push(label.clone());
                    Arc::clone(&old.handle)
                }
                Some(_) => {
                    changes.reloaded.push(label.clone());
                    Arc::new(key.spawn(label, model, env)?)
                }
                None => {
                    changes.added.push(label.clone());
                    Arc::new(key.spawn(label, model, env)?)
                }
            };
            let strategy = model
                .video_strategy
                .as_deref()
                .and_then(|name| config.strategies.get(name));
            let sr1 = model
                .sr1(&key.files, strategy, handle.numerics())
                .map(Arc::from);
            let mr1 = model.mr1(&key.files, strategy).map(Arc::from);
            workers.insert(
                label.clone(),
                Registered {
                    handle,
                    key,
                    sr1,
                    mr1,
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
        Ok((Self { workers }, changes))
    }

    pub(crate) fn get(&self, label: &str) -> Option<Arc<ModelHandle>> {
        self.workers.get(label).map(|w| Arc::clone(&w.handle))
    }

    /// The device `label`'s worker runs on, as resolved from the config, and
    /// where it came from.
    pub(crate) fn device(&self, label: &str) -> Option<ResolvedDevice> {
        self.workers.get(label).map(|w| w.key.device)
    }

    /// The key `label`'s results are cached under; `None` when it has no
    /// worker, or its results aren't cached.
    pub(crate) fn sr1(&self, label: &str) -> Option<Arc<str>> {
        self.workers.get(label).and_then(|w| w.sr1.clone())
    }

    /// `label`'s model revision; `None` when it has no worker, or its files
    /// couldn't be read.
    pub(crate) fn mr1(&self, label: &str) -> Option<Arc<str>> {
        self.workers.get(label).and_then(|w| w.mr1.clone())
    }
}
