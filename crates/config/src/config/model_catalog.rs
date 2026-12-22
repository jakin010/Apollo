//! The [`ModelCatalog`] of the configured models.

use std::collections::BTreeMap;

use super::Config;
use crate::error::ConfigError;
use crate::model::LabelMap;
use apollo_domain::model::{ModelCatalog, ModelName};

impl Config {
    /// Every configured model, enabled or not, with its architecture and its
    /// labels: those the config gives are known, read from `labels_file`,
    /// `taxonomy_file` or a `path` folder's `config.json`; a `vit` or text
    /// `repo` model with neither `id2label` nor `labels_file` waits for its
    /// repo's. Fails with the problems of the
    /// models, as [`Config::validate`] reports them.
    pub fn model_catalog(&self) -> Result<ModelCatalog, ConfigError> {
        let mut errs = Vec::new();
        let label_maps = self.check_models(&mut errs);
        let catalog = self.catalog_with(&label_maps, &mut errs);
        if errs.is_empty() {
            Ok(catalog)
        } else {
            Err(ConfigError::Validation(errs))
        }
    }

    /// The catalog, from the `id2label`, `labels_file` and folder labels
    /// `label_maps` holds by model. A model whose labels the config gives but can't be
    /// read is left pending: the model's own checks report why.
    pub(super) fn catalog_with(
        &self, label_maps: &BTreeMap<String, LabelMap>, errs: &mut Vec<String>,
    ) -> ModelCatalog {
        let mut catalog = ModelCatalog::default();
        for (label, model) in &self.models {
            match label.parse::<ModelName>() {
                Ok(name) => {
                    let labels = model.catalog_labels(label_maps.get(label));
                    catalog.insert(name, model.architecture, labels);
                }
                Err(e) => errs.push(format!("model '{label}': {e}")),
            }
        }
        catalog
    }
}
