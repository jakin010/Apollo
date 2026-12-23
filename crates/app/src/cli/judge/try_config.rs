use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, bail};
use apollo_config::{Config, DatabaseConfig, HashSource, JudgeConfig, PlanConfig, SqliteConfig};
use apollo_domain::MediaKind;
use apollo_domain::model::ModelName;
use apollo_domain::subject::JudgeName;
use apollo_policy::PolicyFile;

use super::dto::{LineContent, SubjectLine};
use crate::ext::{JudgeConfigExt, PlanConfigExt};

/// The config of the in-process engine that tries a judge.
pub(super) struct TryConfig {
    pub(super) config: Config,
    pub(super) judge: JudgeName,
    pub(super) policy: PolicyFile,
    /// The most subjects the judge takes at once.
    pub(super) max_queued: usize,
}

impl TryConfig {
    /// Only `judge`, named `name`, and the models its policy uses, with nothing
    /// else in the process that could refuse or report the subjects, a plan for
    /// each kind of media the policy takes, and a database in `scratch`.
    pub(super) fn new(
        config: &Config, name: &str, mut judge: JudgeConfig, scratch: &Path,
    ) -> anyhow::Result<Self> {
        let policy = judge.parsed_policy()?;
        let max_queued = judge.max_queued as usize;
        let mut cfg = config.clone();
        let no_plans = BTreeMap::new();
        let used = policy.models_to_check(&no_plans);
        let used: BTreeSet<&str> = used.into_iter().map(ModelName::as_str).collect();
        cfg.models.retain(|model, _| used.contains(model.as_str()));
        // The scratch database has no lists.
        if let Some((model, _)) = cfg
            .models
            .iter()
            .find(|(_, model)| model.hash_source == Some(HashSource::Database))
        {
            bail!(
                "model `{model}` matches against a blocklist in the database, which a try run \
                 can't read; use a config for the try run that gives the model `hash_list` with a \
                 file of the list"
            );
        }

        // The run itself keeps to the judge's limit. A task gives its place back
        // only after it reads as finished, so the engine could refuse the next
        // subject.
        if judge.max_queued > 0 {
            judge.max_queued = u32::MAX;
        }
        cfg.judges = BTreeMap::from([(name.to_string(), judge)]);
        cfg.plans.clear();
        cfg.webhook = None;
        cfg.metrics.enabled = false;
        cfg.app.max_pending = 0;
        cfg.app.max_pending_bulk = 0;
        cfg.app.max_memory = "0".into();
        cfg.database = DatabaseConfig {
            sqlite: Some(SqliteConfig {
                path: scratch.join("try.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        cfg.limits.allow_local_files = true;
        cfg.limits.local_roots = Vec::new();
        cfg.validate()
            .context("the config of the try run is invalid")?;

        // After the check, which reports what is wrong in `require`.
        let screens = &policy.screens;
        for (kind, screens) in [
            (MediaKind::Image, &screens.image),
            (MediaKind::Video, &screens.video),
        ] {
            let require = screens.as_ref().map_or(&[][..], |s| &s.require);
            if !require.is_empty() {
                let plan = PlanConfig::for_media(require)?;
                cfg.plans.insert(kind.modality().as_str().to_string(), plan);
            }
        }
        Ok(Self {
            config: cfg,
            judge: name.parse()?,
            policy,
            max_queued,
        })
    }

    /// Whether the policy requires a result of media of `kind`.
    pub(super) fn takes(&self, kind: MediaKind) -> bool {
        self.config.plans.contains_key(kind.modality().as_str())
    }

    /// Lets the engine read the folders the media of `subjects` is in.
    pub(super) fn allow_media_of(&mut self, subjects: &[SubjectLine]) {
        let parts = subjects.iter().flat_map(|subject| &subject.parts);
        let folders: BTreeSet<String> = parts
            .filter_map(|part| match &part.content {
                LineContent::Media { path, .. } => path.parent(),
                LineContent::Text(_) => None,
            })
            .map(|folder| folder.to_string_lossy().into_owned())
            .collect();
        self.config.limits.local_roots = folders.into_iter().collect();
    }
}
