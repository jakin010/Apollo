use std::collections::{BTreeMap, BTreeSet};

use apollo_domain::judgement::SetAbout;
use apollo_domain::model::{ModelLabels, ModelName};
use apollo_domain::plan::ValueRef;
use apollo_domain::{MediaKind, Plan};

use super::{PolicyCheck, PolicyWarning, SensitiveWords, WarningProblem};
use crate::file::{ScreensTable, SetTable};

/// One place where the policy reads a label of a model.
struct LabelUse<'a> {
    /// The table that names the model.
    key: String,
    model: &'a ModelName,
    label: &'a str,
    /// `None` while it depends on labels that aren't known.
    trigger: Option<f32>,
    /// `review_from`, with its key. A floor leaves it to its evidence.
    review_from: Option<(String, f32)>,
    /// Whether one field or part at the trigger is enough.
    fires_alone: bool,
}

impl LabelUse<'_> {
    /// Whether `label` of `model` at `threshold` is enough to trigger this. Also
    /// true when the trigger isn't known yet, so that nothing false is reported.
    fn fires(&self, model: &ModelName, label: &str, threshold: f32) -> bool {
        self.fires_alone
            && self.model == model
            && self.label == label
            && self.trigger.is_none_or(|trigger| trigger <= threshold)
    }
}

/// What is allowed but likely wrong, in a policy without errors.
impl<'a> PolicyCheck<'a> {
    /// In the order a policy is usually written in.
    pub(crate) fn warnings(mut self, plans: &BTreeMap<String, Plan>) -> Vec<PolicyWarning> {
        let uses = self.label_uses();
        self.plan_stops(plans, &uses);
        self.not_required(plans, &uses);
        self.screen_stops(&uses);
        self.scan_stops(&uses);
        self.cut_scores(&uses);
        self.cut_labels(&uses);
        self.never_run(&uses);
        if self.llm.is_some() {
            self.not_pinned(&uses);
        }

        let file = self.file;
        if file.screens.text.is_none() && !(file.fields.is_empty() && file.roles.is_empty()) {
            self.warn("screens.text", WarningProblem::NoTextScreens);
        }
        for (index, set) in file.sets.iter().enumerate() {
            self.set_words(&format!("sets[{index}]"), set);
        }
        self.warnings.sort_by_cached_key(PolicyWarning::place);
        self.warnings
    }

    fn warn(&mut self, key: impl Into<String>, problem: WarningProblem) {
        self.warnings.push(PolicyWarning {
            key: key.into(),
            problem,
        });
    }

    /// In the order a policy is usually written in.
    fn label_uses(&self) -> Vec<LabelUse<'a>> {
        let file = self.file;
        let mut uses = Vec::new();
        if let Some(rule) = &file.injection {
            uses.push(LabelUse {
                key: "injection".to_string(),
                model: &rule.model,
                label: &rule.label,
                trigger: self.trigger(&rule.model, &rule.label, rule.trigger),
                review_from: Some(("injection.review_from".to_string(), rule.review_from)),
                fires_alone: true,
            });
        }
        for (set_index, set) in file.sets.iter().enumerate() {
            for (index, label) in set.labels.iter().enumerate() {
                let key = format!("sets[{set_index}].labels[{index}]");
                for (index, evidence) in label.evidence.iter().enumerate() {
                    uses.push(LabelUse {
                        key: format!("{key}.evidence[{index}]"),
                        model: &evidence.model,
                        label: &evidence.label,
                        trigger: self.trigger(&evidence.model, &evidence.label, evidence.trigger),
                        review_from: label
                            .review_from
                            .map(|review_from| (format!("{key}.review_from"), review_from)),
                        fires_alone: true,
                    });
                }
                if let Some(floor) = &label.floor {
                    uses.push(LabelUse {
                        key: format!("{key}.floor"),
                        model: &floor.model,
                        label: &floor.label,
                        trigger: Some(floor.min_score),
                        review_from: None,
                        fires_alone: floor.min_count == 1,
                    });
                }
            }
        }
        uses
    }

    fn plan_stops(&mut self, plans: &BTreeMap<String, Plan>, uses: &[LabelUse<'_>]) {
        for (name, plan) in plans {
            for (index, stage) in plan.stages.iter().enumerate() {
                let later = &plan.stages[index + 1..];
                let Some((key, hidden)) = self.file.screens.first_required_of(later) else {
                    continue;
                };
                for step in &stage.steps {
                    let Some(stop_if) = &step.stop_if else {
                        continue;
                    };
                    let threshold = stop_if.threshold;
                    for label in self.label_names(&step.model, &stop_if.labels) {
                        if !uses
                            .iter()
                            .any(|read| read.fires(&step.model, label, threshold))
                        {
                            let problem = WarningProblem::PlanStop {
                                plan: name.clone(),
                                hidden: hidden.model.clone(),
                                model: step.model.clone(),
                                label: label.to_string(),
                                threshold,
                            };
                            self.warn(format!("{key}.model"), problem);
                        }
                    }
                }
            }
        }
    }

    /// Results that a configured plan gives beside all required ones, and that
    /// are left out though the policy reads their model.
    fn not_required(&mut self, plans: &BTreeMap<String, Plan>, uses: &[LabelUse<'_>]) {
        let read: BTreeSet<_> = uses.iter().map(|read| read.model).collect();
        for (kind, key, screens) in self.file.screens.media_kinds() {
            // One warning per result, not per plan.
            let mut seen = BTreeSet::new();
            for (name, plan) in plans {
                if !self.takes(plan, kind) || !screens.all_given_by(plan) {
                    continue;
                }
                for (index, stage) in plan.stages.iter().enumerate() {
                    for step in &stage.steps {
                        let (model, from) = (&step.model, plan.model_read(&step.from));
                        if !read.contains(model)
                            || screens.requires(plan, step)
                            || !seen.insert((model, from))
                        {
                            continue;
                        }
                        let mut later = plan.stages[index + 1..].iter().flat_map(|s| &s.steps);
                        let is_gate = step.stop_if.is_some()
                            && later.any(|step| screens.requires(plan, step));
                        let problem = WarningProblem::NotRequired {
                            plan: name.clone(),
                            model: model.clone(),
                            from: from.cloned(),
                            kind,
                            is_gate,
                        };
                        self.warn(format!("{key}.require"), problem);
                    }
                }
            }
        }
    }

    /// Whether a source of this kind can be classified by `plan`.
    fn takes(&self, plan: &Plan, kind: MediaKind) -> bool {
        plan.steps().all(|step| {
            self.model(&step.model)
                .is_some_and(|facts| step.from != ValueRef::Input || facts.takes(kind))
        })
    }

    fn screen_stops(&mut self, uses: &[LabelUse<'_>]) {
        let Some(text) = &self.file.screens.text else {
            return;
        };
        // A stop in the last stage skips nothing.
        let before_last = text.stages.len().saturating_sub(1);
        for (key, stage) in text.stages().take(before_last) {
            for (key, step) in stage.steps(key) {
                let Some(stop_if) = &step.stop_if else {
                    continue;
                };
                for (index, label) in stop_if.labels.iter().enumerate() {
                    if !uses
                        .iter()
                        .any(|read| read.fires(&step.model, label, stop_if.threshold))
                    {
                        let problem = WarningProblem::ScreenStop {
                            model: step.model.clone(),
                            label: label.clone(),
                            threshold: stop_if.threshold,
                        };
                        self.warn(format!("{key}.stop_if.labels[{index}]"), problem);
                    }
                }
            }
        }
    }

    fn scan_stops(&mut self, uses: &[LabelUse<'_>]) {
        let Some(video) = &self.file.screens.video else {
            return;
        };
        let mut seen = BTreeSet::new();
        for (key, result) in video.required(ScreensTable::VIDEO) {
            let model = &result.model;
            let Some(facts) = self.model(model).filter(|facts| facts.early_exit) else {
                continue;
            };
            let Some(scan) = &facts.scan else { continue };
            if !seen.insert(model) {
                continue;
            }
            for label in self.label_names(model, &scan.labels) {
                if !uses
                    .iter()
                    .any(|read| read.fires(model, label, scan.threshold))
                {
                    let problem = WarningProblem::ScanStop {
                        model: model.clone(),
                        label: label.to_string(),
                        threshold: scan.threshold,
                    };
                    self.warn(format!("{key}.model"), problem);
                }
            }
        }
    }

    fn cut_scores(&mut self, uses: &[LabelUse<'_>]) {
        for read in uses {
            let (Some((key, review_from)), Some(facts), Some(label)) = (
                &read.review_from,
                self.model(read.model),
                self.label(read.model, read.label),
            ) else {
                continue;
            };
            let kept = facts.lowest_kept(label.id);
            if *review_from < kept {
                let problem = WarningProblem::ReviewBelowKept {
                    review_from: *review_from,
                    kept,
                    model: read.model.clone(),
                    label: read.label.to_string(),
                };
                self.warn(key.as_str(), problem);
            }
        }
    }

    fn cut_labels(&mut self, uses: &[LabelUse<'_>]) {
        let mut cut: BTreeMap<&ModelName, (&str, usize, Vec<String>)> = BTreeMap::new();
        for read in uses {
            let Some(facts) = self.model(read.model) else {
                continue;
            };
            let review_from = read.review_from.as_ref().map(|(_, score)| *score);
            let mut scores = read.trigger.into_iter().chain(review_from);
            if let Some(max_kept) = facts.max_kept
                && scores.any(|score| facts.can_hide(score))
            {
                let (_, _, labels) =
                    cut.entry(read.model)
                        .or_insert((&read.key, max_kept, Vec::new()));
                if !labels.iter().any(|label| label == read.label) {
                    labels.push(read.label.to_string());
                }
            }
        }
        for (model, (key, max_kept, labels)) in cut {
            let problem = WarningProblem::CutByCount {
                model: model.clone(),
                max_kept,
                labels,
            };
            self.warn(format!("{key}.model"), problem);
        }
    }

    fn never_run(&mut self, uses: &[LabelUse<'_>]) {
        let screens = &self.file.screens;
        let mut run: BTreeSet<&ModelName> = screens
            .steps()
            .map(|(_, step)| &step.model)
            .chain(screens.required().map(|(_, result)| &result.model))
            .collect();
        for read in uses {
            // One warning per model.
            if run.insert(read.model) {
                let problem = WarningProblem::NeverRun(read.model.clone());
                self.warn(format!("{}.model", read.key), problem);
            }
        }
    }

    fn not_pinned(&mut self, uses: &[LabelUse<'_>]) {
        let screens = &self.file.screens;
        let steps = screens
            .steps()
            .map(|(key, step)| (format!("{key}.model"), &step.model));
        let required = screens.required().flat_map(|(key, result)| {
            let from = result.from.as_ref();
            let from = from.map(|from| (format!("{key}.from"), from));
            std::iter::once((format!("{key}.model"), &result.model)).chain(from)
        });
        let read = uses
            .iter()
            .map(|read| (format!("{}.model", read.key), read.model));
        let mut seen = BTreeSet::new();
        for (key, model) in steps.chain(required).chain(read) {
            if self.model(model).is_some_and(|facts| !facts.pinned) && seen.insert(model) {
                self.warn(key, WarningProblem::NotPinned(model.clone()));
            }
        }
    }

    /// The names and definitions of a set.
    fn set_words(&mut self, key: &str, set: &SetTable) {
        for (group, _) in SensitiveWords::named_in(&set.id) {
            let problem = WarningProblem::SensitiveSetId {
                set: set.id.clone(),
                group,
            };
            self.warn(format!("{key}.id"), problem);
        }
        if let Some(abstain) = &set.abstain {
            let key = format!("{key}.abstain");
            self.label_words(&key, set.about, &abstain.id, Some(&abstain.definition));
        }
        for (index, label) in set.labels.iter().enumerate() {
            let key = format!("{key}.labels[{index}]");
            let definition = label.definition.as_deref();
            self.label_words(&key, set.about, &label.id, definition);
            let is_blank = definition.is_none_or(|text| text.trim().is_empty());
            if is_blank && label.evidence.is_empty() {
                self.warn(format!("{key}.definition"), WarningProblem::NoDefinition);
            }
        }
    }

    fn label_words(&mut self, key: &str, about: SetAbout, id: &str, definition: Option<&str>) {
        // In a set about the subject a sensitive id is an error.
        if about == SetAbout::Content {
            for (group, _) in SensitiveWords::named_in(id) {
                let problem = WarningProblem::SensitiveLabelId {
                    label: id.to_string(),
                    group,
                };
                self.warn(format!("{key}.id"), problem);
            }
        }
        for (group, word) in SensitiveWords::named_in(definition.unwrap_or_default()) {
            let problem = WarningProblem::SensitiveDefinition { word, group };
            self.warn(format!("{key}.definition"), problem);
        }
    }

    /// The names of the labels `ids` of `model`; none while they aren't known.
    fn label_names(&self, model: &ModelName, ids: &[u32]) -> Vec<&'a str> {
        match self.model(model).map(|facts| &facts.labels) {
            Some(ModelLabels::Known(labels)) => labels
                .iter()
                .filter(|label| ids.contains(&label.id))
                .map(|label| label.name.as_str())
                .collect(),
            _ => Vec::new(),
        }
    }
}
