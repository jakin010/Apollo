//! The [`ModelFactsMap`] of the configured models: what the check of a policy
//! knows of them.

use super::Config;
use crate::model::ModelConfig;
use crate::strategy::StrategyConfig;
use apollo_domain::model::{ModelCatalog, ModelLabels};
use apollo_domain::{Architecture, ModelInput, OutputKind};
use apollo_policy::{ModelFacts, ModelFactsMap};

impl Config {
    /// What a policy's check knows of every configured model, enabled or not.
    /// Labels that come from a model's repo, or that can't be read, are pending.
    /// The models' own problems are [`Config::validate`]'s to report.
    pub fn model_facts(&self) -> ModelFactsMap {
        let mut ignored = Vec::new();
        let label_maps = self.check_models(&mut ignored);
        self.facts_with(&self.catalog_with(&label_maps, &mut ignored))
    }

    /// The facts, with the labels `catalog` holds.
    pub(super) fn facts_with(&self, catalog: &ModelCatalog) -> ModelFactsMap {
        let mut facts = ModelFactsMap::default();
        for (name, known) in catalog.iter() {
            let Some(model) = self.models.get(name.as_str()) else {
                continue;
            };
            // Without exactly one of the two, the model is refused and what its
            // labels are meant to be isn't known.
            let labels = if model.architecture == Architecture::Siglip
                && model.labels.is_empty() == model.taxonomy_file.is_none()
            {
                ModelLabels::LabelsPending
            } else {
                known.labels.clone()
            };
            let strategy = self.scan_strategy(model);
            let scan = strategy.and_then(|_| model.effective_scan());
            facts.insert(
                name.clone(),
                ModelFacts {
                    architecture: model.architecture,
                    enabled: model.enabled,
                    labels,
                    trigger: model.trigger.clone().map(Into::into),
                    kept: model.kept_scores(),
                    max_kept: model.max_kept(),
                    emits_hashes: model.emit_hashes.unwrap_or(false),
                    video_strategy: model
                        .video_strategy
                        .as_ref()
                        .is_some_and(|name| self.strategies.contains_key(name)),
                    confirm: strategy.and_then(StrategyConfig::confirm),
                    early_exit: scan.is_some()
                        && strategy.is_some_and(|strategy| strategy.early_exit),
                    scan_from_trigger: scan.is_some() && model.scan_uses_trigger(),
                    scan: scan.map(Into::into),
                    pinned: model.is_pinned(),
                    added_at_restart: false,
                },
            );
        }
        facts
    }

    /// The strategy `model` scores a video's frames with. `None` for a model
    /// that takes or gives text: no scan of it is confirmed or stopped.
    fn scan_strategy(&self, model: &ModelConfig) -> Option<&StrategyConfig> {
        let scores_frames = model.architecture.input() == ModelInput::Image
            && model.architecture.output() != OutputKind::Text;
        let name = model.video_strategy.as_ref().filter(|_| scores_frames)?;
        self.strategies.get(name)
    }
}
