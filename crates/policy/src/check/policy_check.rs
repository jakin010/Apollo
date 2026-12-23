use apollo_domain::model::ModelName;
use apollo_domain::{Label, ModelInput};

use super::{PolicyProblem, PolicyWarning};
use crate::error::PolicyError;
use crate::facts::{ModelFacts, ModelFactsMap};
use crate::file::PolicyFile;
use crate::policy::LlmRules;

/// Checks a policy against the rules that need more than its names to resolve.
/// A name that doesn't resolve is reported by the compiler: here it only
/// switches off the rules that need it, so one mistake gives one error.
pub(crate) struct PolicyCheck<'a> {
    pub(super) file: &'a PolicyFile,
    facts: &'a ModelFactsMap,
    /// `None` for a rule judge.
    pub(super) llm: Option<LlmRules>,
    errors: Vec<PolicyError>,
    pub(super) warnings: Vec<PolicyWarning>,
}

impl<'a> PolicyCheck<'a> {
    pub(crate) fn new(
        file: &'a PolicyFile, facts: &'a ModelFactsMap, llm: Option<LlmRules>,
    ) -> Self {
        Self {
            file,
            facts,
            llm,
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Every broken rule, in no set order.
    pub(crate) fn errors(mut self) -> Vec<PolicyError> {
        self.structure();
        self.evidence();
        self.errors
    }

    pub(super) fn report(&mut self, key: impl Into<String>, problem: PolicyProblem) {
        self.errors.push(PolicyError {
            file: None,
            key: key.into(),
            problem,
        });
    }

    /// The facts of a model that can be used.
    pub(super) fn model(&self, name: &ModelName) -> Option<&'a ModelFacts> {
        self.facts.usable(name).ok()
    }

    /// Whether `name` is a usable model that reads no text.
    pub(super) fn takes_images(&self, name: &ModelName) -> bool {
        self.model(name)
            .is_some_and(|facts| facts.architecture.input() == ModelInput::Image)
    }

    /// The one label of `model` named `name`, once its labels are known.
    pub(super) fn label(&self, model: &ModelName, name: &str) -> Option<&'a Label> {
        match self.model(model)?.labels_named(name)[..] {
            [label] => Some(label),
            _ => None,
        }
    }

    /// Whether the compiler refuses `model` or its label `name`. Pending labels
    /// aren't refused yet.
    pub(super) fn is_refused(&self, model: &ModelName, name: &str) -> bool {
        match self.model(model) {
            Some(facts) => !facts.labels.is_pending() && self.label(model, name).is_none(),
            None => true,
        }
    }
}
