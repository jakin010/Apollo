//! The configured models, for `Catalog.Get`.

use apollo_domain::MediaKind;
use apollo_domain::model::{ModelInput, ModelLabels};

use super::Engine;
use crate::dto::catalog_entry::CatalogEntry;

impl Engine {
    /// Every configured model, by name: its architecture, what it reads,
    /// its labels or that they are pending (never read from disk or
    /// downloaded here), its repo and revision (empty for a `path` model),
    /// and the device its worker opened.
    #[cfg_attr(not(test), expect(dead_code, reason = "the Catalog service calls it"))]
    pub(crate) fn catalog(&self) -> Vec<CatalogEntry> {
        // One snapshot, for the catalog, the config and the workers alike.
        let live = self.live();
        let known = live.catalog.models();
        live.config
            .models
            .iter()
            .map(|(name, cfg)| {
                let labels = name
                    .parse()
                    .ok()
                    .and_then(|name| known.get(&name))
                    .map_or(ModelLabels::LabelsPending, |model| model.labels.clone());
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
}
