use std::collections::BTreeSet;

use apollo_domain::judgement::SetKind;
use apollo_domain::model::ModelName;
use apollo_domain::{OutputKind, Scale};

use super::{PolicyCheck, PolicyProblem};
use crate::file::{EvidenceTable, FloorTable, LabelTable, RequireTable};

/// The rules of what a model's scores can show.
impl PolicyCheck<'_> {
    pub(super) fn evidence(&mut self) {
        let file = self.file;
        if self.llm.is_some() {
            self.screened_text();
        }
        if let Some(rule) = &file.injection {
            let trigger = self.trigger(&rule.model, &rule.label, rule.trigger);
            self.kept("injection.trigger", &rule.model, &rule.label, trigger);
            self.review_below("injection", rule.review_from, trigger);
        }
        for (set_index, set) in file.sets.iter().enumerate() {
            // A single set may have none of what is checked here.
            if set.kind == SetKind::Multi {
                for (index, label) in set.labels.iter().enumerate() {
                    self.label_rules(&format!("sets[{set_index}].labels[{index}]"), label);
                }
            }
        }
    }

    fn label_rules(&mut self, key: &str, label: &LabelTable) {
        if label.evidence.is_empty() {
            if label.review_from.is_some() {
                let problem = PolicyProblem::ReviewWithoutEvidence;
                self.report(format!("{key}.review_from"), problem);
            }
        } else {
            if label.severity.is_none() {
                let problem = PolicyProblem::EvidenceWithoutSeverity;
                self.report(format!("{key}.severity"), problem);
            }
            if label.provisional_threshold.is_some() {
                let problem = PolicyProblem::ProvisionalWithEvidence;
                self.report(format!("{key}.provisional_threshold"), problem);
            }
        }

        self.one_scale(key, &label.evidence);
        let mut lowest: Option<f32> = None;
        for (index, evidence) in label.evidence.iter().enumerate() {
            let key = format!("{key}.evidence[{index}]");
            let (model, name) = (&evidence.model, &evidence.label);
            if self.model(model).is_some_and(|facts| {
                facts.architecture.scale() == Some(Scale::Similarity) && !facts.emits_hashes
            }) {
                let problem = PolicyProblem::NoHashes(model.clone());
                self.report(format!("{key}.model"), problem);
            }
            let trigger = self.trigger(model, name, evidence.trigger);
            self.kept(&format!("{key}.trigger"), model, name, trigger);
            lowest = lowest.into_iter().chain(trigger).reduce(f32::min);
        }
        if let Some(review_from) = label.review_from {
            self.review_below(key, review_from, lowest);
        }
        if let Some(floor) = &label.floor {
            self.floor(&format!("{key}.floor"), floor, &label.evidence);
        }
    }

    fn one_scale(&mut self, key: &str, evidence: &[EvidenceTable]) {
        let first_with = |scale: Scale| {
            evidence.iter().map(|table| &table.model).find(|model| {
                let facts = self.model(model);
                facts.is_some_and(|facts| facts.architecture.scale() == Some(scale))
            })
        };
        if let (Some(similarity), Some(probability)) = (
            first_with(Scale::Similarity),
            first_with(Scale::Probability),
        ) {
            let problem = PolicyProblem::MixedScales {
                similarity: similarity.clone(),
                probability: probability.clone(),
            };
            self.report(format!("{key}.evidence"), problem);
        }
    }

    fn floor(&mut self, key: &str, floor: &FloorTable, evidence: &[EvidenceTable]) {
        let (model, label) = (&floor.model, &floor.label);
        let min_score = Some(floor.min_score).filter(|score| Self::is_score(*score));
        self.kept(&format!("{key}.min_score"), model, label, min_score);

        // A refused name may be this label, misspelt.
        let may_be_meant = |table: &EvidenceTable| {
            let same = (table.model == *model, table.label == *label);
            match same {
                (true, true) => true,
                (false, false) => false,
                _ => self.is_refused(&table.model, &table.label),
            }
        };
        if !self.is_refused(model, label) && !evidence.iter().any(may_be_meant) {
            let problem = PolicyProblem::FloorWithoutEvidence {
                model: model.clone(),
                label: label.clone(),
            };
            self.report(key, problem);
        }
    }

    /// The trigger of a model's label: the policy's `own`, else the model's.
    /// `None` when there is none, it isn't known yet or it isn't a score.
    pub(super) fn trigger(&self, model: &ModelName, label: &str, own: Option<f32>) -> Option<f32> {
        let configured = || {
            let id = self.label(model, label)?.id;
            self.model(model)?.trigger_for(id)
        };
        own.or_else(configured)
            .filter(|trigger| Self::is_score(*trigger))
    }

    /// Checks that a result of `model` keeps scores of `label` from `score` on.
    fn kept(&mut self, key: &str, model: &ModelName, label: &str, score: Option<f32>) {
        let (Some(score), Some(facts), Some(known)) =
            (score, self.model(model), self.label(model, label))
        else {
            return;
        };
        let kept = facts.lowest_kept(known.id);
        if score < kept {
            let problem = PolicyProblem::BelowKept {
                score,
                kept,
                model: model.clone(),
                label: label.to_string(),
            };
            self.report(key, problem);
        }
    }

    /// `key` is the table that holds `review_from`.
    fn review_below(&mut self, key: &str, review_from: f32, trigger: Option<f32>) {
        let Some(trigger) = trigger else { return };
        if Self::is_score(review_from) && review_from >= trigger {
            let problem = PolicyProblem::ReviewNotBelowTrigger {
                review_from,
                trigger,
            };
            self.report(format!("{key}.review_from"), problem);
        }
    }

    /// Text read from media reaches an LLM's prompt, so the injection model must
    /// read it too.
    fn screened_text(&mut self) {
        let file = self.file;
        for (key, screens) in file.screens.media() {
            let mut seen = BTreeSet::new();
            for (key, result) in screens.required(key) {
                let Some(from) = &result.from else { continue };
                // An image model reads no text, whatever its `from` says.
                if self.takes_images(&result.model) || !self.gives_text(from) || !seen.insert(from)
                {
                    continue;
                }
                let problem = match &file.injection {
                    None => PolicyProblem::NoInjectionRule(from.clone()),
                    Some(rule) if self.takes_images(&rule.model) => {
                        // One mistake, however many texts it leaves unscreened.
                        let problem = PolicyProblem::TakesImages(rule.model.clone());
                        self.report("injection.model", problem);
                        return;
                    }
                    Some(rule) if self.may_screen(&rule.model, from, &screens.require) => continue,
                    Some(rule) => PolicyProblem::TextNotScreened {
                        from: from.clone(),
                        injection: rule.model.clone(),
                    },
                };
                self.report(format!("{key}.from"), problem);
            }
        }
    }

    /// Whether `injection`, a text model, reads the text of `from`, or would without a mistake
    /// that is reported by itself.
    fn may_screen(
        &self, injection: &ModelName, from: &ModelName, require: &[RequireTable],
    ) -> bool {
        self.model(injection).is_none()
            || require.iter().any(|result| match &result.from {
                Some(source) if source == from => {
                    result.model == *injection || self.model(&result.model).is_none()
                }
                Some(source) => result.model == *injection && !self.gives_text(source),
                None => result.model == *injection,
            })
    }

    fn gives_text(&self, model: &ModelName) -> bool {
        self.model(model)
            .is_some_and(|facts| facts.architecture.output() == OutputKind::Text)
    }
}
