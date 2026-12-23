//! The labels of every configured model, as `ListModels` lists them.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use apollo_config::{Config, ModelConfig};
use apollo_domain::model::ModelName;
use apollo_domain::{Architecture, Label, ModelInput};
use apollo_inference::{ModelConfigExt, ModelFiles};

use crate::catalog::PlanCatalog;
use crate::judge::Judges;

/// The labels state of every configured model, enabled or not, by label.
/// Built from the same [`ModelFiles`] the workers load from, so a model's
/// labels here and in its results come from one copy. Reading it never
/// touches the disk or the network.
pub(crate) struct ModelLabels {
    models: RwLock<HashMap<String, ModelLabel>>,
    /// The catalog of the same snapshot, told of labels from the repo as
    /// they are set.
    catalog: Option<Arc<PlanCatalog>>,
    /// The judges of the same snapshot, told as the catalog is.
    judges: Option<Arc<Judges>>,
}

struct ModelLabel {
    /// The repo and revision its labels from the repo would come from.
    repo: String,
    revision: String,
    source: LabelSource,
    state: LabelState,
}

/// What is known of one model's labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LabelState {
    /// Known: empty only for a model that reads text (`paddleocr_vl`).
    Known(Vec<Label>),
    /// Not known yet, and the last reason why.
    NotKnown { reason: String },
}

/// Where a model's labels come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LabelSource {
    /// The config: `id2label`, `labels_file`, a `siglip` model's `labels` or
    /// taxonomy, a `pdq` model's categories, or none for one that reads text.
    Config,
    /// The `id2label` of the repo's `config.json`, for a `vit` or text model
    /// with neither `id2label` nor `labels_file`.
    Repo,
    /// The `id2label` of the folder's `config.json`, for a `vit` or text
    /// `path` model with neither `id2label` nor `labels_file`. Read when the
    /// config is applied; never downloaded.
    Folder,
}

impl LabelSource {
    pub(crate) fn of(model: &ModelConfig) -> Self {
        let takes_label_map = model.architecture == Architecture::Vit
            || model.architecture.input() == ModelInput::Text;
        if model.folder_labels_file().is_some() {
            Self::Folder
        } else if takes_label_map && model.id2label.is_none() && model.labels_file.is_none() {
            Self::Repo
        } else {
            Self::Config
        }
    }

    /// Why labels from this source aren't known, before anything else says.
    fn unknown_reason(self) -> String {
        match self {
            Self::Repo => "the repo's config.json is not cached, or has no usable id2label".into(),
            Self::Config => "a file the model's labels come from could not be read".into(),
            Self::Folder => {
                "the folder's config.json could not be read, or has no usable id2label".into()
            }
        }
    }
}

impl ModelLabel {
    fn takes_repo_labels(&self, repo: &str, revision: &str) -> bool {
        self.source == LabelSource::Repo && self.repo == repo && self.revision == revision
    }
}

impl ModelLabels {
    /// The labels of every model in `config`, from its `files` (read once per
    /// model, shared with the registry) and, for labels from the repo, the
    /// `config.json` already in `cache_dir`. With `previous`, a model whose
    /// labels come from the same repo and revision as before, and whose
    /// `config.json` isn't cached, keeps its earlier state.
    pub(crate) fn build(
        config: &Config, files: &HashMap<String, ModelFiles>, cache_dir: Option<&Path>,
        previous: Option<&ModelLabels>,
    ) -> Self {
        let previous = previous.map(|p| {
            p.models
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let mut models = HashMap::new();
        for (label, model) in &config.models {
            let source = LabelSource::of(model);
            let read = files
                .get(label)
                .and_then(|files| model.labels(files, cache_dir));
            let state = match read {
                Some(labels) => LabelState::Known(labels),
                None => {
                    let kept = previous
                        .as_ref()
                        .and_then(|p| p.get(label))
                        .filter(|old| {
                            source == LabelSource::Repo
                                && old.source == LabelSource::Repo
                                && old.repo == model.repo
                                && old.revision == model.revision()
                        })
                        .map(|old| old.state.clone());
                    kept.unwrap_or_else(|| LabelState::NotKnown {
                        reason: source.unknown_reason(),
                    })
                }
            };
            if let LabelState::NotKnown { reason } = &state {
                tracing::debug!(model = %label, repo = %model.repo, %reason, "labels not known yet");
            }
            models.insert(
                label.clone(),
                ModelLabel {
                    repo: model.repo.clone(),
                    revision: model.revision().to_string(),
                    source,
                    state,
                },
            );
        }
        Self {
            models: RwLock::new(models),
            catalog: None,
            judges: None,
        }
    }

    /// These labels, telling `catalog` of each model's labels from the repo
    /// that [`ModelLabels::set_repo_state`] makes known.
    pub(crate) fn with_catalog(mut self, catalog: Arc<PlanCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// These labels, telling `judges` what they tell the catalog.
    pub(crate) fn with_judges(mut self, judges: Arc<Judges>) -> Self {
        self.judges = Some(judges);
        self
    }

    /// The models whose labels come from `repo` at `revision` and aren't
    /// known yet, by name.
    pub(crate) fn waiting(&self, repo: &str, revision: &str) -> Vec<String> {
        let models = self
            .models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut waiting: Vec<String> = models
            .iter()
            .filter(|(_, m)| {
                m.takes_repo_labels(repo, revision)
                    && matches!(m.state, LabelState::NotKnown { .. })
            })
            .map(|(label, _)| label.clone())
            .collect();
        waiting.sort();
        waiting
    }

    /// Set the state of every model whose labels come from `repo` at
    /// `revision`. Known labels go to the catalog and the judges too.
    pub(crate) fn set_repo_state(&self, repo: &str, revision: &str, state: &LabelState) {
        let mut models = self
            .models
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut names = Vec::new();
        for (label, model) in models
            .iter_mut()
            .filter(|(_, m)| m.takes_repo_labels(repo, revision))
        {
            model.state = state.clone();
            names.extend(label.parse::<ModelName>().ok());
        }
        drop(models);
        let LabelState::Known(labels) = state else {
            return;
        };
        if let Some(catalog) = &self.catalog {
            catalog.labels_arrived(&names, labels);
        }
        if let Some(judges) = &self.judges {
            judges.labels_arrived(&names, labels);
        }
    }

    /// `model`'s labels state; `None` when it isn't configured.
    pub(crate) fn get(&self, model: &str) -> Option<LabelState> {
        self.models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(model)
            .map(|m| m.state.clone())
    }
}
