use super::compiler::Compiler;
use super::{PolicyFile, ScreensTable};
use crate::check::PolicyCheck;
use crate::error::PolicyError;
use crate::facts::ModelFactsMap;
use crate::policy::{Compiled, CompiledAttribute, CompiledTier, LlmRules, Policy, PolicyFormat};

impl PolicyFile {
    /// Resolves the names and triggers of the policy and checks its rules.
    /// Reports every problem, in the order a policy is usually written in,
    /// whatever order this file uses. `llm` is `None` for a rule judge.
    pub fn compile(
        &self, facts: &ModelFactsMap, llm: Option<LlmRules>,
    ) -> Result<Compiled, Vec<PolicyError>> {
        let mut compiler = Compiler::new(facts);
        let screens = compiler.text_screens(self.screens.text.as_ref());
        let image = compiler.required(ScreensTable::IMAGE, self.screens.image.as_ref());
        let video = compiler.required(ScreensTable::VIDEO, self.screens.video.as_ref());
        let injection = self
            .injection
            .as_ref()
            .and_then(|rule| compiler.injection(rule));
        let sets = self
            .sets
            .iter()
            .enumerate()
            .map(|(index, set)| compiler.set(&format!("sets[{index}]"), set))
            .collect();

        let Compiler {
            mut errors,
            waiting,
            probes,
            stop_labels,
            ..
        } = compiler;
        errors.extend(PolicyCheck::new(self, facts, llm).errors());
        if !errors.is_empty() {
            errors.sort_by_cached_key(PolicyError::place);
            return Err(errors);
        }
        if !waiting.is_empty() {
            return Ok(Compiled::Waiting(waiting));
        }
        Ok(Compiled::Ready(Policy {
            format: PolicyFormat,
            fields: self.fields.clone(),
            roles: self.roles.clone(),
            attributes: self
                .attributes
                .iter()
                .map(|(name, kind)| CompiledAttribute {
                    name: name.clone(),
                    kind: *kind,
                })
                .collect(),
            on_missing: self.on_missing,
            max_cut: self.coverage.max_cut,
            max_unchecked: self.coverage.max_unchecked,
            screens,
            image,
            video,
            probes,
            stop_labels,
            injection,
            tiers: self
                .tiers
                .iter()
                .map(|tier| CompiledTier {
                    name: tier.name.clone(),
                    min_severity: tier.min_severity,
                })
                .collect(),
            audit: self.audit.into(),
            sets,
            min_label_mass: llm.map(|rules| rules.min_label_mass),
        }))
    }
}
