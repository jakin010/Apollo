//! A model's labels as the [`ModelCatalog`](apollo_domain::model::ModelCatalog) holds them.

use std::path::Path;

use super::{LabelMap, ModelConfig, Taxonomy};
use apollo_domain::model::ModelLabels;
use apollo_domain::{Architecture, Label};

impl ModelConfig {
    /// The model's labels as the catalog holds them, with `label_map` the
    /// labels its `id2label`, `labels_file` or `path` folder give. A siglip taxonomy that
    /// can't be read leaves them pending; its own checks say why.
    pub(crate) fn catalog_labels(&self, label_map: Option<&LabelMap>) -> ModelLabels {
        let known = match self.architecture {
            Architecture::Siglip => match &self.taxonomy_file {
                None => Some(Label::indexed(&self.labels)),
                Some(file) => Taxonomy::load(Path::new(file)).ok().map(|taxonomy| {
                    taxonomy
                        .children
                        .into_iter()
                        .map(|child| Label {
                            id: child.id,
                            name: child.name,
                        })
                        .collect()
                }),
            },
            Architecture::Pdq => self
                .categories
                .iter()
                .map(|(id, name)| {
                    id.parse().ok().map(|id| Label {
                        id,
                        name: name.clone(),
                    })
                })
                .collect(),
            Architecture::PaddleocrVl => Some(Vec::new()),
            Architecture::Vit
            | Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2 => label_map.map(LabelMap::labels),
        };
        known.map_or(ModelLabels::LabelsPending, ModelLabels::Known)
    }
}
