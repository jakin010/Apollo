use std::collections::BTreeMap;

use super::{Architecture, ModelName};
use crate::value::Label;

/// Every configured model by name: its architecture, and its labels once they
/// are known. The config fills it; labels that come from a model's repo are
/// added when they download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelCatalog {
    models: BTreeMap<ModelName, CatalogModel>,
}

/// One model of a [`ModelCatalog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogModel {
    pub architecture: Architecture,
    pub labels: ModelLabels,
}

/// What is known of a model's labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelLabels {
    /// The model's labels; empty for a model that reads text.
    Known(Vec<Label>),
    /// They come from the model's repo and haven't been read yet.
    LabelsPending,
}

impl ModelCatalog {
    /// Adds `name`, or replaces what was known of it.
    pub fn insert(&mut self, name: ModelName, architecture: Architecture, labels: ModelLabels) {
        self.models.insert(
            name,
            CatalogModel {
                architecture,
                labels,
            },
        );
    }

    pub fn get(&self, name: &ModelName) -> Option<&CatalogModel> {
        self.models.get(name)
    }

    /// The labels of the model named `name`; pending for a name the catalog
    /// doesn't hold (yet), or that isn't a model name.
    pub fn labels_of(&self, name: &str) -> ModelLabels {
        name.parse()
            .ok()
            .and_then(|name| self.get(&name))
            .map_or(ModelLabels::LabelsPending, |model| model.labels.clone())
    }

    /// Records the labels of `name` once they are known. Returns `false`, and
    /// changes nothing, when the catalog has no such model.
    pub fn set_labels(&mut self, name: &ModelName, labels: Vec<Label>) -> bool {
        match self.models.get_mut(name) {
            Some(model) => {
                model.labels = ModelLabels::Known(labels);
                true
            }
            None => false,
        }
    }

    /// Every model, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&ModelName, &CatalogModel)> {
        self.models.iter()
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }
}

impl ModelLabels {
    /// The label with id `id`; `None` while the labels are pending.
    pub fn get(&self, id: u32) -> Option<&Label> {
        match self {
            Self::Known(labels) => labels.iter().find(|label| label.id == id),
            Self::LabelsPending => None,
        }
    }

    pub fn is_pending(&self) -> bool {
        matches!(self, Self::LabelsPending)
    }
}
