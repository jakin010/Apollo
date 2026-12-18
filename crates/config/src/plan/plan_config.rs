use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::plan_error::{PlanError, PlanProblem};
use super::plan_step::PlanStep;
use crate::pipeline::StopIf as ConfigStopIf;
use apollo_domain::model::{CatalogModel, ModelCatalog, ModelLabels, ModelName};
use apollo_domain::plan::{Plan, Stage, Step, StepName, StopIf, ValueRef};
use apollo_domain::{ModelInput, OutputKind};

/// `[plans.<name>]`: the stages a task runs over each unit, in order. The
/// steps of a stage run at the same time; a step reads the input or the
/// output of a step of an earlier stage.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanConfig {
    pub stages: Vec<PlanStage>,
}

/// `[[plans.<name>.stages]]`: steps that run at the same time.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStage {
    pub steps: Vec<PlanStep>,
}

/// A plan that compiled, and the steps whose `stop_if` is checked only when
/// their model's labels arrive.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledPlan {
    pub plan: Plan,
    /// Steps with a `stop_if` on a model whose labels are pending, in plan
    /// order.
    pub waiting_for_labels: Vec<StepName>,
}

impl PlanConfig {
    /// One stage that runs each of `models` on the input (`models = [a, b]`),
    /// each step named after its model.
    pub fn from_models(models: impl IntoIterator<Item = ModelName>) -> Self {
        let steps: Vec<PlanStep> = models.into_iter().map(PlanStep::new).collect();
        let stages = if steps.is_empty() {
            Vec::new()
        } else {
            vec![PlanStage { steps }]
        };
        Self { stages }
    }

    /// Type-checks every edge and `stop_if` against `catalog`, and gives the
    /// plan. The error names the plan `name` and its first problem: empty
    /// stages and step names first, then each step, stage by stage.
    pub fn compile(&self, name: &str, catalog: &ModelCatalog) -> Result<CompiledPlan, PlanError> {
        self.compile_steps(catalog).map_err(|problem| PlanError {
            plan: name.to_string(),
            problem,
        })
    }

    fn compile_steps(&self, catalog: &ModelCatalog) -> Result<CompiledPlan, PlanProblem> {
        if self.stages.is_empty() {
            return Err(PlanProblem::NoStages);
        }
        let mut stage_of: BTreeMap<StepName, usize> = BTreeMap::new();
        for (index, stage) in self.stages.iter().enumerate() {
            if stage.steps.is_empty() {
                return Err(PlanProblem::EmptyStage { stage: index + 1 });
            }
            for step in &stage.steps {
                let name = step.step_name()?;
                if stage_of.insert(name.clone(), index).is_some() {
                    return Err(PlanProblem::DuplicateStep(name));
                }
            }
        }

        let mut stages = Vec::with_capacity(self.stages.len());
        let mut models: BTreeMap<StepName, &CatalogModel> = BTreeMap::new();
        let mut waiting_for_labels = Vec::new();
        for (index, stage) in self.stages.iter().enumerate() {
            let mut steps = Vec::with_capacity(stage.steps.len());
            let mut compiled = Vec::with_capacity(stage.steps.len());
            for step in &stage.steps {
                let name = step.step_name()?;
                let model = catalog
                    .get(&step.model)
                    .ok_or_else(|| PlanProblem::UnknownModel {
                        step: name.clone(),
                        model: step.model.clone(),
                    })?;
                Self::check_from(&name, &step.from, model, index, &stage_of, &models)?;
                let stop_if = match &step.stop_if {
                    None => None,
                    Some(stop_if) => {
                        let checked = Self::check_stop_if(&name, &step.model, model, stop_if)?;
                        if model.labels.is_pending() {
                            waiting_for_labels.push(name.clone());
                        }
                        Some(checked)
                    }
                };
                compiled.push((name.clone(), model));
                steps.push(Step {
                    name,
                    model: step.model.clone(),
                    from: step.from.clone(),
                    stop_if,
                });
            }
            models.extend(compiled);
            stages.push(Stage { steps });
        }
        Ok(CompiledPlan {
            plan: Plan { stages },
            waiting_for_labels,
        })
    }

    /// `from` is the input, or a step of an earlier stage whose output the
    /// step's model takes. `earlier` holds the models of the steps of the
    /// earlier stages.
    fn check_from(
        step: &StepName, from: &ValueRef, model: &CatalogModel, stage: usize,
        stage_of: &BTreeMap<StepName, usize>, earlier: &BTreeMap<StepName, &CatalogModel>,
    ) -> Result<(), PlanProblem> {
        let source = match from {
            ValueRef::Input => return Ok(()),
            ValueRef::InputAudio => {
                return Err(PlanProblem::ReadsAudio { step: step.clone() });
            }
            ValueRef::Output(source) => source,
        };
        let (step, from) = (step.clone(), source.clone());
        let Some(producer) = earlier.get(source) else {
            return Err(match stage_of.get(source) {
                None => PlanProblem::UnknownSource { step, from },
                Some(&at) if at == stage => PlanProblem::SameStage { step, from },
                Some(_) => PlanProblem::LaterStage { step, from },
            });
        };
        let takes = model.architecture.input();
        let gives = producer.architecture.output();
        if takes == ModelInput::Text && gives == OutputKind::Text {
            Ok(())
        } else {
            Err(PlanProblem::WrongType {
                step,
                takes,
                from,
                gives,
            })
        }
    }

    /// A `stop_if` names label ids of a model that classifies. Ids are checked
    /// now when the model's labels are known, and when they arrive otherwise.
    fn check_stop_if(
        step: &StepName, model_name: &ModelName, model: &CatalogModel, stop_if: &ConfigStopIf,
    ) -> Result<StopIf, PlanProblem> {
        if stop_if.model.is_some() {
            return Err(PlanProblem::StopIfModel { step: step.clone() });
        }
        if stop_if.labels.is_empty() {
            return Err(PlanProblem::StopIfNoLabels { step: step.clone() });
        }
        if !(0.0..=1.0).contains(&stop_if.threshold) {
            return Err(PlanProblem::StopIfThreshold {
                step: step.clone(),
                threshold: stop_if.threshold,
            });
        }
        if model.architecture.output() == OutputKind::Text {
            return Err(PlanProblem::StopIfOnText {
                step: step.clone(),
                model: model_name.clone(),
            });
        }
        if let ModelLabels::Known(_) = &model.labels
            && let Some(&id) = stop_if
                .labels
                .iter()
                .find(|&&id| model.labels.get(id).is_none())
        {
            return Err(PlanProblem::StopIfUnknownLabel {
                step: step.clone(),
                model: model_name.clone(),
                id,
            });
        }
        Ok(StopIf {
            labels: stop_if.labels.clone(),
            threshold: stop_if.threshold,
        })
    }
}
