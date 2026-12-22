use std::collections::BTreeSet;

use apollo_domain::judgement::{SetAbout, SetKind};
use apollo_domain::subject::FieldName;
use apollo_domain::{ModelInput, OutputKind};

use super::{KeyPath, PolicyCheck, PolicyProblem, SensitiveWords};
use crate::file::{EvidenceTable, LabelTable, MediaScreensTable, SetTable, StepTable};

/// A set answers with one letter per option.
const MAX_OPTIONS: usize = 26;

/// The tier a subject gets when too much of it went unread.
const LOW_COVERAGE: &str = "low_coverage";

/// The rules of single values and of the file's shape.
impl PolicyCheck<'_> {
    pub(super) fn structure(&mut self) {
        let file = self.file;
        self.names(indexed(
            "fields",
            "",
            file.fields.iter().map(FieldName::as_str),
        ));
        self.names(indexed("roles", "", file.roles.iter().map(String::as_str)));
        self.names(file.attributes.keys().map(|name| {
            let key = KeyPath("attributes").join(name);
            (key, name.as_str())
        }));
        self.text_screens();
        for (key, screens) in file.screens.media() {
            self.required(key, screens);
        }
        if let Some(rule) = &file.injection {
            self.severity("injection.severity", rule.severity);
            self.score("injection.review_from", Some(rule.review_from));
            self.score("injection.trigger", rule.trigger);
        }
        self.tiers();
        self.audit_rates();

        if file.sets.is_empty() {
            self.report("sets", PolicyProblem::Empty);
        }
        self.names(indexed(
            "sets",
            ".id",
            file.sets.iter().map(|set| set.id.as_str()),
        ));
        for (index, set) in file.sets.iter().enumerate() {
            self.set(&format!("sets[{index}]"), set);
        }
    }

    fn text_screens(&mut self) {
        let Some(text) = &self.file.screens.text else {
            return;
        };
        if text.stages.is_empty() {
            self.report("screens.text.stages", PolicyProblem::Empty);
        }
        for (key, stage) in text.stages() {
            if stage.steps.is_empty() {
                self.report(format!("{key}.steps"), PolicyProblem::Empty);
            }
            for (key, step) in stage.steps(key) {
                self.step(&key, step);
            }
        }
    }

    fn step(&mut self, key: &str, step: &StepTable) {
        if self.takes_images(&step.model) {
            let problem = PolicyProblem::TakesImages(step.model.clone());
            self.report(format!("{key}.model"), problem);
        }
        let Some(stop_if) = &step.stop_if else {
            return;
        };
        if stop_if.labels.is_empty() {
            self.report(format!("{key}.stop_if.labels"), PolicyProblem::Empty);
        }
        if !(0.0..=1.0).contains(&stop_if.threshold) {
            let problem = PolicyProblem::StopThresholdOutOfRange(stop_if.threshold);
            self.report(format!("{key}.stop_if.threshold"), problem);
        }
    }

    fn required(&mut self, key: &'static str, screens: &MediaScreensTable) {
        for (index, (key, result)) in screens.required(key).enumerate() {
            let name = &result.model;
            if screens.require[..index].contains(result) {
                let problem = PolicyProblem::Twice(name.to_string());
                self.report(format!("{key}.model"), problem);
                continue;
            }
            let model = self.model(name).map(|facts| facts.architecture);
            let Some(from) = &result.from else {
                match model {
                    Some(model) if model.input() == ModelInput::Text => {
                        self.report(format!("{key}.from"), PolicyProblem::NoFrom(name.clone()));
                    }
                    Some(model) if model.output() == OutputKind::Text => {
                        let problem = PolicyProblem::OnlyReadsText(name.clone());
                        self.report(format!("{key}.model"), problem);
                    }
                    _ => {}
                }
                continue;
            };
            let Some(source) = self.model(from) else {
                continue;
            };
            if model.is_some_and(|model| model.input() == ModelInput::Image) {
                let problem = PolicyProblem::FromOnImageModel(name.clone());
                self.report(format!("{key}.from"), problem);
            } else if source.architecture.output() != OutputKind::Text {
                let problem = PolicyProblem::GivesNoText(from.clone());
                self.report(format!("{key}.from"), problem);
            }
        }
    }

    fn tiers(&mut self) {
        let tiers = &self.file.tiers;
        self.names(indexed(
            "tiers",
            ".name",
            tiers.iter().map(|tier| tier.name.as_str()),
        ));
        let mut severities = BTreeSet::new();
        for (index, tier) in tiers.iter().enumerate() {
            if tier.name == LOW_COVERAGE {
                let problem = PolicyProblem::ReservedTier(tier.name.clone());
                self.report(format!("tiers[{index}].name"), problem);
            }
            let key = format!("tiers[{index}].min_severity");
            self.severity(&key, tier.min_severity);
            if Self::is_severity(tier.min_severity) && !severities.insert(tier.min_severity) {
                self.report(key, PolicyProblem::Twice(tier.min_severity.to_string()));
            }
        }
    }

    fn audit_rates(&mut self) {
        let audit = &self.file.audit;
        for (key, rate) in [
            ("audit.base_rate", Some(audit.base_rate)),
            ("audit.rates.below_review", audit.rates.below_review),
            ("audit.rates.review", audit.rates.review),
            ("audit.rates.triggered", audit.rates.triggered),
            ("audit.rates.high", audit.rates.high),
        ] {
            if let Some(rate) = rate.filter(|rate| !(0.0..=1.0).contains(rate)) {
                self.report(key, PolicyProblem::RateOutOfRange(rate));
            }
        }
    }

    fn set(&mut self, key: &str, set: &SetTable) {
        let abstain_key = format!("{key}.abstain");
        let abstain = match (set.kind, &set.abstain) {
            (SetKind::Single, None) => {
                self.report(abstain_key, PolicyProblem::NoAbstain);
                None
            }
            (SetKind::Multi, Some(_)) => {
                self.report(abstain_key, PolicyProblem::NotInMultiSet);
                None
            }
            (SetKind::Single, Some(abstain)) => {
                Some((format!("{abstain_key}.id"), abstain.id.as_str()))
            }
            (SetKind::Multi, None) => None,
        };

        let labels_key = format!("{key}.labels");
        let options = set.labels.len() + usize::from(abstain.is_some());
        if set.labels.is_empty() {
            self.report(labels_key.as_str(), PolicyProblem::Empty);
        } else if set.kind == SetKind::Single && options > MAX_OPTIONS {
            self.report(labels_key.as_str(), PolicyProblem::TooManyOptions(options));
        }
        let ids = set.labels.iter().map(|label| label.id.as_str());
        let ids = abstain.into_iter().chain(indexed(&labels_key, ".id", ids));
        if set.about == SetAbout::Subject {
            for (key, id) in ids.clone() {
                for (group, _) in SensitiveWords::named_in(id) {
                    let label = id.to_string();
                    self.report(&key, PolicyProblem::SensitiveLabelId { label, group });
                }
            }
        }
        self.names(ids);

        for (index, label) in set.labels.iter().enumerate() {
            let key = format!("{labels_key}[{index}]");
            match set.kind {
                SetKind::Single => self.single_label(&key, label),
                SetKind::Multi => self.multi_label(&key, label),
            }
        }
    }

    fn single_label(&mut self, key: &str, label: &LabelTable) {
        for (name, is_set) in [
            ("severity", label.severity.is_some()),
            ("review_from", label.review_from.is_some()),
            (
                "provisional_threshold",
                label.provisional_threshold.is_some(),
            ),
            ("evidence", !label.evidence.is_empty()),
            ("floor", label.floor.is_some()),
        ] {
            if is_set {
                self.report(format!("{key}.{name}"), PolicyProblem::NotInSingleSet);
            }
        }
    }

    fn multi_label(&mut self, key: &str, label: &LabelTable) {
        if let Some(severity) = label.severity {
            self.severity(&format!("{key}.severity"), severity);
        }
        // Where one of these isn't allowed, its value doesn't matter.
        if label.evidence.is_empty() {
            let provisional_key = format!("{key}.provisional_threshold");
            self.score(&provisional_key, label.provisional_threshold);
        } else {
            self.score(&format!("{key}.review_from"), label.review_from);
        }
        for (index, evidence) in label.evidence.iter().enumerate() {
            let key = format!("{key}.evidence[{index}]");
            self.score(&format!("{key}.trigger"), evidence.trigger);
            let is_same = |other: &EvidenceTable| {
                other.model == evidence.model && other.label == evidence.label
            };
            if label.evidence[..index].iter().any(is_same) {
                let problem = PolicyProblem::Twice(evidence.label.clone());
                self.report(format!("{key}.label"), problem);
            }
        }
        if let Some(floor) = &label.floor {
            self.score(&format!("{key}.floor.min_score"), Some(floor.min_score));
            if floor.min_count == 0 {
                self.report(format!("{key}.floor.min_count"), PolicyProblem::BelowOne);
            }
        }
    }

    /// Checks names that must differ, each with its key.
    fn names<'n>(&mut self, names: impl Iterator<Item = (String, &'n str)>) {
        let mut seen = BTreeSet::new();
        for (key, name) in names {
            // Every name follows the rule of a field's.
            if name.parse::<FieldName>().is_err() {
                self.report(key, PolicyProblem::NotAName(name.to_string()));
            } else if !seen.insert(name) {
                self.report(key, PolicyProblem::Twice(name.to_string()));
            }
        }
    }

    fn severity(&mut self, key: &str, severity: u32) {
        if !Self::is_severity(severity) {
            self.report(key, PolicyProblem::SeverityOutOfRange(severity));
        }
    }

    fn is_severity(severity: u32) -> bool {
        (1..=100).contains(&severity)
    }

    fn score(&mut self, key: &str, score: Option<f32>) {
        if let Some(score) = score.filter(|score| !Self::is_score(*score)) {
            self.report(key, PolicyProblem::ScoreOutOfRange(score));
        }
    }

    /// Whether `score` can be a trigger or another lowest score.
    pub(super) fn is_score(score: f32) -> bool {
        score > 0.0 && score <= 1.0
    }
}

/// Each name with its key, `<list>[<index>]<end>`.
fn indexed<'n>(
    list: &str, end: &str, names: impl Iterator<Item = &'n str> + Clone,
) -> impl Iterator<Item = (String, &'n str)> + Clone {
    names
        .enumerate()
        .map(move |(index, name)| (format!("{list}[{index}]{end}"), name))
}
