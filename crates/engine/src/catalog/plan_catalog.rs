use std::collections::BTreeMap;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use apollo_config::{Config, PlanConfig, PlanError, PlanProblem};
use apollo_domain::Label;
use apollo_domain::model::{ModelCatalog, ModelLabels as CatalogLabels, ModelName};
use apollo_domain::plan::{Plan, StepName};

use crate::EngineError;
use crate::live::{LabelSource, LabelState, ModelLabels};

/// The [`ModelCatalog`] of one config and its compiled plans, each enabled
/// or disabled. A `stop_if` on a model whose labels are pending is checked
/// when they arrive ([`PlanCatalog::labels_arrived`]); a failing check
/// disables the plan for as long as the snapshot lives.
pub(crate) struct PlanCatalog {
    state: RwLock<State>,
}

struct State {
    models: ModelCatalog,
    plans: BTreeMap<String, CatalogPlan>,
}

/// One compiled plan of a [`PlanCatalog`].
struct CatalogPlan {
    plan: Plan,
    /// The steps whose `stop_if` waits for its model's labels, in plan order.
    waiting_for_labels: Vec<StepName>,
    /// Why the plan is disabled; `None` while it is enabled.
    disabled: Option<PlanError>,
}

impl PlanCatalog {
    /// The catalog of `config`, with the labels `labels` knows. Plans compile
    /// against the labels the config gives (inline, a file, a `path`
    /// folder); labels from a model's repo that are already known (cached,
    /// or kept from the snapshot before) arrive once the plans are compiled,
    /// so a `stop_if` they fail disables its plan, as a download would,
    /// instead of refusing the config.
    pub(crate) fn build(config: &Config, labels: &ModelLabels) -> Result<Self, EngineError> {
        let mut models = ModelCatalog::default();
        let mut from_repo = Vec::new();
        for (label, model) in &config.models {
            let name: ModelName = label
                .parse()
                .map_err(|e| EngineError::Config(format!("model '{label}': {e}")))?;
            let known = match labels.get(label) {
                Some(LabelState::Known(known)) => Some(known),
                Some(LabelState::NotKnown { .. }) | None => None,
            };
            let entry = match (LabelSource::of(model), known) {
                (LabelSource::Repo, Some(known)) => {
                    from_repo.push((name.clone(), known));
                    CatalogLabels::LabelsPending
                }
                (_, Some(known)) => CatalogLabels::Known(known),
                (_, None) => CatalogLabels::LabelsPending,
            };
            models.insert(name, model.architecture, entry);
        }
        let catalog =
            Self::compile(models, &config.plans).map_err(|e| EngineError::Config(e.to_string()))?;
        for (name, known) in from_repo {
            catalog.labels_arrived(&[name], &known);
        }
        Ok(catalog)
    }

    /// Every plan of `plans` compiled against `models`, all enabled. Fails
    /// with the first plan, by name, that doesn't compile.
    pub(crate) fn compile(
        models: ModelCatalog, plans: &BTreeMap<String, PlanConfig>,
    ) -> Result<Self, PlanError> {
        let plans = plans
            .iter()
            .map(|(name, config)| {
                let compiled = config.compile(name, &models)?;
                let plan = CatalogPlan {
                    plan: compiled.plan,
                    waiting_for_labels: compiled.waiting_for_labels,
                    disabled: None,
                };
                Ok((name.clone(), plan))
            })
            .collect::<Result<_, PlanError>>()?;
        Ok(Self {
            state: RwLock::new(State { models, plans }),
        })
    }

    #[cfg_attr(
        not(any(test, feature = "test-util")),
        expect(dead_code, reason = "the new submit and status paths read it")
    )]
    pub(crate) fn models(&self) -> ModelCatalog {
        self.read().models.clone()
    }

    /// The plan `name`: `None` when there is no such plan, the reason when it
    /// is disabled.
    #[cfg_attr(
        not(any(test, feature = "test-util")),
        expect(dead_code, reason = "the new submit path reads it")
    )]
    pub(crate) fn plan(&self, name: &str) -> Option<Result<Plan, PlanError>> {
        let state = self.read();
        let plan = state.plans.get(name)?;
        Some(match &plan.disabled {
            Some(reason) => Err(reason.clone()),
            None => Ok(plan.plan.clone()),
        })
    }

    /// The disabled plans by name, each with the reason.
    #[cfg_attr(not(test), expect(dead_code, reason = "the new status path reads it"))]
    pub(crate) fn disabled(&self) -> BTreeMap<String, PlanError> {
        self.read()
            .plans
            .iter()
            .filter_map(|(name, plan)| Some((name.clone(), plan.disabled.clone()?)))
            .collect()
    }

    /// Records `labels` as the labels of each of `models` whose labels were
    /// pending, and checks every `stop_if` that waited for them. A model
    /// whose labels are known already keeps them, and is not checked again.
    pub(crate) fn labels_arrived(&self, models: &[ModelName], labels: &[Label]) {
        let mut state = self.write();
        let State {
            models: catalog,
            plans,
        } = &mut *state;
        let mut arrived = Vec::new();
        for name in models {
            if catalog.get(name).is_some_and(|m| m.labels.is_pending()) {
                catalog.set_labels(name, labels.to_vec());
                arrived.push(name);
            }
        }
        if arrived.is_empty() {
            return;
        }
        for (name, plan) in plans.iter_mut() {
            plan.check_arrived(name, &arrived, labels);
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CatalogPlan {
    /// Checks the waiting `stop_if` of each step that runs one of `models`
    /// against `labels`, and disables the plan `name` on the first label id
    /// it doesn't have, in plan order.
    fn check_arrived(&mut self, name: &str, models: &[&ModelName], labels: &[Label]) {
        let plan = &self.plan;
        let mut failure = None;
        self.waiting_for_labels.retain(|step_name| {
            let Some(step) = plan.step(step_name) else {
                return false;
            };
            if !models.contains(&&step.model) {
                return true;
            }
            let missing = step.stop_if.as_ref().and_then(|stop_if| {
                stop_if
                    .labels
                    .iter()
                    .find(|&&id| !labels.iter().any(|label| label.id == id))
            });
            if let Some(&id) = missing
                && failure.is_none()
            {
                failure = Some(PlanError {
                    plan: name.to_string(),
                    problem: PlanProblem::StopIfUnknownLabel {
                        step: step_name.clone(),
                        model: step.model.clone(),
                        id,
                    },
                });
            }
            false
        });
        if let Some(reason) = failure
            && self.disabled.is_none()
        {
            tracing::warn!(plan = %name, %reason, "plan disabled: its model's labels arrived and a `stop_if` names a label they don't have");
            self.disabled = Some(reason);
        }
    }
}
