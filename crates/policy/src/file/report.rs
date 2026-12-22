use std::collections::BTreeMap;

use apollo_domain::Plan;
use apollo_domain::model::ModelName;

use super::PolicyFile;
use crate::check::{PolicyCheck, PolicyWarning};
use crate::facts::ModelFactsMap;
use crate::policy::LlmRules;

/// What an operator should know of a policy beside its errors.
impl PolicyFile {
    /// What is allowed but likely wrong, in the order a policy is
    /// usually written in. Only for a file that compiles, `Waiting` included; what needs labels that aren't known
    /// yet is left out. `plans` are the configured plans, by name.
    pub fn warnings(
        &self, facts: &ModelFactsMap, plans: &BTreeMap<String, Plan>, llm: Option<LlmRules>,
    ) -> Vec<PolicyWarning> {
        PolicyCheck::new(self, facts, llm).warnings(plans)
    }

    /// The set id and label id of every label that only an LLM can score.
    pub fn labels_without_evidence(&self) -> Vec<(&str, &str)> {
        self.sets
            .iter()
            .flat_map(|set| set.labels.iter().map(move |label| (set, label)))
            .filter(|(_, label)| label.evidence.is_empty())
            .map(|(set, label)| (set.id.as_str(), label.id.as_str()))
            .collect()
    }

    /// The required models whose earlier results all go stale, those of images
    /// too, when their configured trigger changes.
    pub fn models_stale_on_trigger(&self, facts: &ModelFactsMap) -> Vec<&ModelName> {
        let mut models = Vec::new();
        for (_, result) in self.screens.required() {
            let stale = facts
                .get(&result.model)
                .is_some_and(|facts| facts.scan.is_some() && facts.scan_from_trigger);
            if stale && !models.contains(&&result.model) {
                models.push(&result.model);
            }
        }
        models
    }
}
