//! The configured models and judges, for `Catalog.Get`.

use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::model::{ModelInput, ModelLabels};

use super::Engine;
use crate::dto::catalog_entry::CatalogEntry;
use crate::dto::catalog_judge::CatalogJudge;

impl Engine {
    /// Every configured model, by name: its architecture, what it reads,
    /// its labels or that they are pending (never read from disk or
    /// downloaded here), its repo and revision (empty for a `path` model),
    /// and the device its worker opened.
    pub fn catalog(&self) -> Vec<CatalogEntry> {
        // One snapshot, for the catalog, the config and the workers alike.
        let live = self.live();
        let known = live.catalog.models();
        live.config
            .models
            .iter()
            .map(|(name, cfg)| {
                let labels = known.labels_of(name);
                let revision = if cfg.repo.is_empty() {
                    String::new()
                } else {
                    cfg.revision().to_string()
                };
                CatalogEntry {
                    name: name.clone(),
                    architecture: cfg.architecture,
                    modality: match cfg.architecture.input() {
                        ModelInput::Image => MediaKind::Image,
                        ModelInput::Text => MediaKind::Text,
                    },
                    labels,
                    repo: cfg.repo.clone(),
                    revision,
                    device: live
                        .workers
                        .get(name)
                        .and_then(|worker| worker.device().spec()),
                }
            })
            .collect()
    }

    /// Every judge that runs, by name: its state and what its policy file says
    /// a request can hold, also while the policy waits for labels.
    pub fn catalog_judges(&self) -> Vec<CatalogJudge> {
        let secret = self.secret_watch().map(Arc::as_ref);
        self.live()
            .judges
            .all()
            .into_iter()
            .map(|(name, judge)| {
                let state = judge.state(secret, &self.inner.blocklists);
                CatalogJudge::new(name, state, judge.file())
            })
            .collect()
    }

    /// `model`'s labels as the catalog holds them now (pending until its
    /// repo's labels arrive or a load reads them); `None` for a model that
    /// isn't configured.
    pub fn model_labels(&self, model: &str) -> Option<ModelLabels> {
        let live = self.live();
        live.config
            .models
            .contains_key(model)
            .then(|| live.catalog.models().labels_of(model))
    }
}
