//! The reloadable part of the engine.
//!
//! A reload ([`Engine::reload`](crate::Engine::reload)) validates the new
//! config, keeps the model workers whose weights do not depend on anything
//! that changed (see `registry::LoadKey`), and swaps in a new [`Live`]
//! snapshot. Tasks already running keep the snapshot they started with, so
//! they finish on one config, and a removed model's worker exits once they are
//! done. Settings that only take effect at startup are kept at their running
//! values and reported, so the config the engine shows is always the one in
//! effect.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use apollo_config::Config;
use apollo_inference::ModelFiles;
use apollo_media::FetchLimits;

use crate::catalog::PlanCatalog;
use crate::dto::RegistryChanges;
use crate::live::{ModelLabels, Registry, WorkerEnv};
use crate::workers;
use crate::{EngineError, Overload, WebhookSink};

/// One config and everything derived from it.
pub(crate) struct Live {
    pub(crate) config: Arc<Config>,
    pub(crate) registry: Registry,
    /// The new engine's workers, each on its model's own device, beside the
    /// legacy ones `registry` holds until the new engine replaces it.
    pub(crate) workers: workers::Registry,
    /// The labels of every configured model, enabled or not.
    pub(crate) labels: ModelLabels,
    /// The models' catalog and the compiled plans, which `labels` tells of
    /// labels from the repo as they arrive.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the new submit and status paths read it")
    )]
    pub(crate) catalog: Arc<PlanCatalog>,
    pub(crate) webhook: Option<Arc<dyn WebhookSink>>,
    /// The receiver [`Live::webhook`] delivers to (see [`WebhookSink::target`]).
    pub(crate) webhook_target: Option<String>,
    /// SSRF / resource limits applied to remote input fetches.
    pub(crate) fetch_limits: FetchLimits,
    /// Max decoded pixels (`width * height`) per image; `None` disables the cap.
    pub(crate) max_pixels: Option<u64>,
    /// Soft memory cap in bytes (see [`crate::limits::memory`]); `None` disables it.
    pub(crate) max_memory_bytes: Option<u64>,
    /// Max items queued or in flight before submissions are rejected; `0` = off.
    pub(crate) max_pending: usize,
    /// 1 for the startup config, then one more per reload.
    pub(crate) generation: u64,
    pub(crate) loaded_at: SystemTime,
    /// Settings the last reload kept at their running values until a restart.
    pub(crate) restart_required: Vec<String>,
}

impl Live {
    /// The snapshot of `config`: its legacy and new workers (each carrying
    /// over those of `previous` whose load key is unchanged; a new worker
    /// whose device fails refuses the config) and its models' labels, all
    /// from one read of each model's files, and its compiled plans. A plan
    /// that doesn't compile refuses the config before any worker is built.
    pub(crate) fn build(
        config: Arc<Config>, env: &WorkerEnv<'_>, previous: Option<&Live>,
        webhook: Option<Arc<dyn WebhookSink>>, generation: u64,
    ) -> Result<(Self, RegistryChanges), EngineError> {
        let files: HashMap<String, ModelFiles> = config
            .models
            .iter()
            .map(|(label, model)| (label.clone(), ModelFiles::read(model)))
            .collect();
        let labels = ModelLabels::build(
            &config,
            &files,
            env.cache_dir.map(PathBuf::as_path),
            previous.map(|p| &p.labels),
        );
        let catalog = Arc::new(PlanCatalog::build(&config, &labels)?);
        let labels = labels.with_catalog(Arc::clone(&catalog));
        // The reload reports the legacy registry's changes until the new
        // engine replaces it.
        let (workers, _) =
            workers::Registry::build(&config, &files, env, previous.map(|p| &p.workers))?;
        let (registry, changes) =
            Registry::build(&config, &files, env, previous.map(|p| &p.registry))?;
        Ok((
            Self::new(
                config, registry, workers, labels, catalog, webhook, generation,
            ),
            changes,
        ))
    }

    fn new(
        config: Arc<Config>, registry: Registry, workers: workers::Registry, labels: ModelLabels,
        catalog: Arc<PlanCatalog>, webhook: Option<Arc<dyn WebhookSink>>, generation: u64,
    ) -> Self {
        let limits = &config.limits;
        let fetch_limits = FetchLimits {
            allowed_schemes: limits.allowed_schemes.clone(),
            block_private_ips: limits.block_private_ips,
            max_download_bytes: limits.max_download_bytes(),
            connect_timeout: timeout(limits.connect_timeout),
            read_timeout: timeout(limits.read_timeout),
            download_timeout: timeout(limits.download_timeout),
            allow_local_files: limits.allow_local_files,
            local_roots: limits.local_roots.iter().map(PathBuf::from).collect(),
        };
        Self {
            fetch_limits,
            max_pixels: (limits.max_pixels != 0).then_some(limits.max_pixels),
            max_memory_bytes: config.app.max_memory_bytes(),
            max_pending: config.app.max_pending as usize,
            registry,
            workers,
            labels,
            catalog,
            webhook_target: webhook.as_ref().map(|s| s.target()),
            webhook,
            generation,
            loaded_at: SystemTime::now(),
            restart_required: Vec::new(),
            config,
        }
    }

    /// Refuse an item when one of its `models` already has its own `max_pending`
    /// items admitted.
    pub(crate) fn check_models(
        &self, admitted: &HashMap<String, usize>, models: &[String],
    ) -> Result<(), EngineError> {
        for label in models {
            let limit = self
                .config
                .models
                .get(label)
                .map_or(0, |m| m.max_pending as usize);
            let n = admitted.get(label).copied().unwrap_or(0);
            if limit > 0 && n >= limit {
                return Err(EngineError::Overloaded {
                    reason: Overload::Model,
                    message: format!("model '{label}' has {n} inputs in flight, limit {limit}"),
                });
            }
        }
        Ok(())
    }
}

/// A timeout setting in seconds; `0` = no limit.
fn timeout(secs: u32) -> Option<Duration> {
    (secs != 0).then(|| Duration::from_secs(secs.into()))
}
