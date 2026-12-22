use std::collections::BTreeMap;

use apollo_domain::Label;
use apollo_domain::model::{ModelLabels, ModelName};

use super::ModelFacts;
use crate::check::PolicyProblem;

/// The facts of every configured model, by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelFactsMap {
    models: BTreeMap<ModelName, ModelFacts>,
}

impl ModelFactsMap {
    /// Adds `name`, or replaces what was known of it.
    pub fn insert(&mut self, name: ModelName, facts: ModelFacts) {
        self.models.insert(name, facts);
    }

    pub fn get(&self, name: &ModelName) -> Option<&ModelFacts> {
        self.models.get(name)
    }

    /// The facts of a model a policy can use, else why it can't.
    pub(crate) fn usable(&self, name: &ModelName) -> Result<&ModelFacts, PolicyProblem> {
        match self.get(name) {
            None => Err(PolicyProblem::ModelNotConfigured(name.clone())),
            Some(facts) if !facts.enabled => Err(PolicyProblem::ModelDisabled(name.clone())),
            Some(facts) if facts.added_at_restart => {
                Err(PolicyProblem::ModelAddedAtRestart(name.clone()))
            }
            Some(facts) => Ok(facts),
        }
    }

    /// Every model, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&ModelName, &ModelFacts)> {
        self.models.iter()
    }

    /// Records the labels of `name` once they are known. Returns `false`, and
    /// changes nothing, when there is no such model.
    pub fn set_labels(&mut self, name: &ModelName, labels: Vec<Label>) -> bool {
        match self.models.get_mut(name) {
            Some(model) => {
                model.labels = ModelLabels::Known(labels);
                true
            }
            None => false,
        }
    }
}
