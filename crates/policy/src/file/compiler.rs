use apollo_domain::judgement::SetKind;
use apollo_domain::model::ModelName;
use apollo_domain::{Label, ModelInput, Plan, Scale, Stage, Step, StopIf, ValueRef};

use super::{InjectionTable, LabelTable, MediaScreensTable, SetTable, StepTable, TextScreensTable};
use crate::check::PolicyProblem;
use crate::error::PolicyError;
use crate::facts::{ModelFacts, ModelFactsMap};
use crate::policy::{
    CompiledAbstain, CompiledFloor, CompiledInjection, CompiledLabel, CompiledSet, ModelProbes,
    Probe, ProbeRef, RequiredResult, StopLabels,
};

/// Compiles the parts of a policy. A part that can't be compiled is left out of
/// its result, and is always in `errors` or `waiting`.
pub(super) struct Compiler<'a> {
    facts: &'a ModelFactsMap,
    pub(super) errors: Vec<PolicyError>,
    /// Models whose labels the policy names before they are known.
    pub(super) waiting: Vec<ModelName>,
    pub(super) probes: Vec<ModelProbes>,
    pub(super) stop_labels: Vec<StopLabels>,
}

impl<'a> Compiler<'a> {
    pub(super) fn new(facts: &'a ModelFactsMap) -> Self {
        Self {
            facts,
            errors: Vec::new(),
            waiting: Vec::new(),
            probes: Vec::new(),
            stop_labels: Vec::new(),
        }
    }

    pub(super) fn text_screens(&mut self, screens: Option<&TextScreensTable>) -> Plan {
        let mut screened = Vec::new();
        let mut stages = Vec::new();
        for (key, stage) in screens.iter().flat_map(|screens| screens.stages()) {
            let mut steps = Vec::new();
            for (key, table) in stage.steps(key) {
                steps.extend(self.screen(&key, table, &mut screened));
            }
            stages.push(Stage { steps });
        }
        Plan { stages }
    }

    /// `screened` holds the models of the steps before this one.
    fn screen<'t>(
        &mut self, key: &str, table: &'t StepTable, screened: &mut Vec<&'t ModelName>,
    ) -> Option<Step> {
        let model = &table.model;
        let model_key = format!("{key}.model");
        // A model name is always a step name, except the reserved ones.
        let name = model.as_str().parse().ok();
        let facts = if name.is_none() {
            self.report(model_key, PolicyProblem::ReservedScreen(model.clone()));
            self.facts.get(model)
        } else if screened.contains(&model) {
            self.report(model_key, PolicyProblem::ScreenedTwice(model.clone()));
            self.facts.get(model)
        } else {
            screened.push(model);
            self.model(model_key, model)
        };

        // A model that can't screen text gives one error, not one per label too.
        let facts = facts.filter(|facts| facts.architecture.input() == ModelInput::Text);
        let stop_if = match (&table.stop_if, facts) {
            (Some(stop_if), Some(facts)) => {
                let mut labels: Vec<Label> = Vec::new();
                for (index, label) in stop_if.labels.iter().enumerate() {
                    let key = format!("{key}.stop_if.labels[{index}]");
                    labels.extend(self.label(key, model, facts, label).cloned());
                }
                let gate = StopIf {
                    labels: labels.iter().map(|label| label.id).collect(),
                    threshold: stop_if.threshold,
                };
                self.stop_labels.push(StopLabels {
                    model: model.clone(),
                    labels,
                });
                Some(gate)
            }
            _ => None,
        };
        Some(Step {
            name: name?,
            model: model.clone(),
            from: ValueRef::Input,
            stop_if,
        })
    }

    pub(super) fn required(
        &mut self, kind: &'static str, screens: Option<&MediaScreensTable>,
    ) -> Option<Vec<RequiredResult>> {
        let screens = screens?;
        for (key, result) in screens.required(kind) {
            self.model(format!("{key}.model"), &result.model);
            if let Some(from) = &result.from {
                self.model(format!("{key}.from"), from);
            }
        }
        let results = screens.require.iter().map(|result| RequiredResult {
            model: result.model.clone(),
            from: result.from.clone(),
        });
        Some(results.collect())
    }

    pub(super) fn injection(&mut self, rule: &InjectionTable) -> Option<CompiledInjection> {
        let review_from = Some(rule.review_from);
        let probe = self.probe(
            "injection", &rule.model, &rule.label, rule.trigger, review_from,
        )?;
        Some(CompiledInjection {
            probe,
            severity: rule.severity,
            review_from: rule.review_from,
        })
    }

    pub(super) fn set(&mut self, key: &str, set: &SetTable) -> CompiledSet {
        CompiledSet {
            id: set.id.clone(),
            kind: set.kind,
            about: set.about,
            abstain: set.abstain.as_ref().map(|abstain| CompiledAbstain {
                id: abstain.id.clone(),
                definition: abstain.definition.clone(),
            }),
            labels: set
                .labels
                .iter()
                .enumerate()
                .map(|(index, label)| {
                    self.set_label(&format!("{key}.labels[{index}]"), set.kind, label)
                })
                .collect(),
        }
    }

    fn set_label(&mut self, key: &str, kind: SetKind, label: &LabelTable) -> CompiledLabel {
        let review_from = label.review_from;
        // The check refuses both in a single set, whatever they name.
        let (evidence_tables, floor) = match kind {
            SetKind::Single => (&[][..], None),
            SetKind::Multi => (&label.evidence[..], label.floor.as_ref()),
        };
        let mut evidence = Vec::new();
        for (index, table) in evidence_tables.iter().enumerate() {
            let key = format!("{key}.evidence[{index}]");
            evidence
                .extend(self.probe(&key, &table.model, &table.label, table.trigger, review_from));
        }
        let floor = floor.and_then(|floor| {
            let key = format!("{key}.floor");
            let min_score = Some(floor.min_score);
            let probe = self.probe(&key, &floor.model, &floor.label, min_score, review_from)?;
            Some(CompiledFloor {
                probe,
                min_count: floor.min_count,
            })
        });
        CompiledLabel {
            id: label.id.clone(),
            definition: label.definition.clone(),
            severity: label.severity,
            review_from,
            provisional_threshold: label.provisional_threshold,
            evidence,
            floor,
        }
    }

    /// The probe of `label` of `model`, which the table at `key` names. Without
    /// `trigger` it gets the model's own.
    fn probe(
        &mut self, key: &str, model: &ModelName, label: &str, trigger: Option<f32>,
        review_from: Option<f32>,
    ) -> Option<ProbeRef> {
        let facts = self.model(format!("{key}.model"), model)?;
        let blocklist = facts.architecture.scale() == Some(Scale::Similarity);
        let no_trigger = PolicyProblem::NoTrigger {
            model: model.clone(),
            label: label.to_string(),
            blocklist,
        };
        // Whatever the label's id turns out to be, no trigger covers it.
        if trigger.is_none() && facts.trigger.is_none() && facts.labels.is_pending() {
            self.report(format!("{key}.trigger"), no_trigger);
            return None;
        }
        let label = self.label(format!("{key}.label"), model, facts, label)?;
        let Some(trigger) = trigger.or_else(|| facts.trigger_for(label.id)) else {
            self.report(format!("{key}.trigger"), no_trigger);
            return None;
        };
        Some(self.add_probe(
            model,
            Probe {
                label: label.clone(),
                trigger,
                review_from,
                confirm: facts.confirm,
                blocklist,
                reads_text: facts.architecture.input() == ModelInput::Text,
            },
        ))
    }

    /// Adds `probe` unless `model` has an equal one.
    fn add_probe(&mut self, model: &ModelName, probe: Probe) -> ProbeRef {
        let place = self.probes.iter().position(|known| &known.model == model);
        let place = place.unwrap_or_else(|| {
            self.probes.push(ModelProbes {
                model: model.clone(),
                probes: Vec::new(),
            });
            self.probes.len() - 1
        });
        let of_model = &mut self.probes[place];
        let known = of_model.probes.iter().position(|known| known == &probe);
        let index = known.unwrap_or_else(|| {
            of_model.probes.push(probe);
            of_model.probes.len() - 1
        });
        ProbeRef {
            model: model.clone(),
            index: index as u32,
        }
    }

    /// The facts of a model that can be used; else reports why not.
    fn model(&mut self, key: String, name: &ModelName) -> Option<&'a ModelFacts> {
        match self.facts.usable(name) {
            Ok(facts) => Some(facts),
            Err(problem) => {
                self.report(key, problem);
                None
            }
        }
    }

    /// The one label of `model` named `name`. Without one, reports why, or
    /// waits for the model's labels.
    fn label(
        &mut self, key: String, model: &ModelName, facts: &'a ModelFacts, name: &str,
    ) -> Option<&'a Label> {
        if facts.labels.is_pending() {
            if !self.waiting.contains(model) {
                self.waiting.push(model.clone());
            }
            return None;
        }
        let problem = match facts.labels_named(name)[..] {
            [label] => return Some(label),
            [] => PolicyProblem::UnknownLabel {
                model: model.clone(),
                label: name.to_string(),
            },
            [first, second, ..] => PolicyProblem::SameLabelName {
                model: model.clone(),
                label: name.to_string(),
                ids: [first.id, second.id],
            },
        };
        self.report(key, problem);
        None
    }

    fn report(&mut self, key: String, problem: PolicyProblem) {
        self.errors.push(PolicyError {
            file: None,
            key,
            problem,
        });
    }
}
