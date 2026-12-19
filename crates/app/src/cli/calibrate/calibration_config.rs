use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, anyhow, bail};
use apollo_config::Config;

/// The config of the CLI's in-process calibration engine. What a calibration
/// run changes in how a model scores (no early exit, no cache, every label
/// kept) is the engine's calibration profile, not this config.
pub(super) struct CalibrationConfig(pub(super) Config);

impl CalibrationConfig {
    /// Only `model`, with nothing else in the process that could refuse or
    /// report its examples, and a database in `scratch`.
    pub(super) fn new(
        config: &Config, model: &str, scratch: &Path, roots: Vec<String>,
    ) -> anyhow::Result<Self> {
        let mut cfg = config.clone();
        let mut m = cfg
            .models
            .get(model)
            .cloned()
            .ok_or_else(|| anyhow!("no model '{model}' in the config"))?;
        // The calibration database is a scratch one, which has no lists.
        if m.hash_source == Some(apollo_config::HashSource::Database) {
            bail!(
                "model '{model}' matches against a blocklist in the database, which calibration \
                 can't read; calibrate a copy of it with `hash_list` set to a file of the list"
            );
        }
        m.enabled = true;
        // Every example is submitted before any is waited for, so the model's own
        // admission limit must not refuse one (`[app].max_pending` is lifted below).
        m.max_pending = 0;
        cfg.models = BTreeMap::from([(model.to_string(), m)]);
        cfg.pipelines.clear();
        cfg.plans.clear();
        cfg.webhook = None;
        cfg.metrics.enabled = false;
        cfg.app.max_pending = 0;
        // Nor may the memory cap refuse one partway (this run is the only work).
        cfg.app.max_memory = "0".into();
        cfg.database = apollo_config::DatabaseConfig {
            sqlite: Some(apollo_config::SqliteConfig {
                path: scratch.join("calibrate.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        cfg.limits.allow_local_files = true;
        cfg.limits.local_roots = roots;
        cfg.validate()
            .context("the calibration config is invalid")?;
        Ok(Self(cfg))
    }
}
