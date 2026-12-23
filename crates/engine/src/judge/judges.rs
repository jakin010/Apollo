use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use apollo_config::Config;
use apollo_domain::Label;
use apollo_domain::model::ModelName;
use apollo_domain::plan::Plan;
use apollo_domain::subject::JudgeName;
use apollo_policy::ModelFactsMap;

use super::judge::Judge;
use crate::EngineError;
use crate::live::{LabelSource, LabelState, ModelLabels};

/// The judges of one config, by name. A policy whose labels are pending is
/// compiled again when they arrive ([`Judges::labels_arrived`]).
#[derive(Default)]
pub(crate) struct Judges {
    state: RwLock<State>,
    /// The enabled configured plans, which a policy's warnings are about.
    plans: BTreeMap<String, Plan>,
}

#[derive(Default)]
struct State {
    /// What the policies compile against.
    facts: ModelFactsMap,
    judges: BTreeMap<JudgeName, Arc<Judge>>,
}

impl Judges {
    /// The judges of `config`. Policies compile against the labels the config
    /// gives (inline, a file, a `path` folder), and the first judge, by name,
    /// whose policy has errors refuses the config. Labels from a model's repo
    /// that are already known come after that, so a policy they fail makes
    /// its judge unavailable, as a download would. A judge that `previous` has
    /// too goes on with its counts.
    pub(crate) fn build(
        config: &Arc<Config>, labels: &ModelLabels, plans: BTreeMap<String, Plan>,
        previous: Option<&Judges>,
    ) -> Result<Self, EngineError> {
        if config.judges.is_empty() {
            return Ok(Self::default());
        }
        let mut facts = config.model_facts();
        let mut from_repo = Vec::new();
        for (label, model) in &config.models {
            let Some(LabelState::Known(known)) = labels.get(label) else {
                continue;
            };
            let name: ModelName = label
                .parse()
                .map_err(|e| EngineError::Config(format!("model '{label}': {e}")))?;
            if LabelSource::of(model) == LabelSource::Repo {
                from_repo.push((name, known));
            } else {
                facts.set_labels(&name, known);
            }
        }
        let mut judges = config
            .judges
            .iter()
            .map(|(name, judge)| {
                let refused = |e: String| EngineError::Config(format!("judge `{name}`: {e}"));
                let key: JudgeName = name.parse().map_err(|e| refused(format!("{e}")))?;
                let kept = previous.and_then(|judges| judges.get(&key));
                let cell = kept.map_or_else(Arc::default, |judge| Arc::clone(&judge.cell));
                let judge = Judge::build(config, judge, &facts, cell).map_err(refused)?;
                Ok((key, judge))
            })
            .collect::<Result<BTreeMap<_, _>, EngineError>>()?;

        let mut arrived = Vec::new();
        for (name, known) in from_repo {
            facts.set_labels(&name, known);
            arrived.push(name);
        }
        for (name, judge) in &mut judges {
            if judge.waits_for(&arrived) {
                judge.check_again(name, &facts);
            }
            judge.find_warnings(name, &facts, &plans);
        }
        let judges = judges
            .into_iter()
            .map(|(name, judge)| (name, Arc::new(judge)))
            .collect();
        Ok(Self {
            state: RwLock::new(State { facts, judges }),
            plans,
        })
    }

    /// The judge `name` as it is now: labels that arrive later don't change
    /// what this returned.
    pub(crate) fn get(&self, name: &JudgeName) -> Option<Arc<Judge>> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        state.judges.get(name).cloned()
    }

    /// Every judge as it is now, in name order.
    pub(crate) fn all(&self) -> Vec<(JudgeName, Arc<Judge>)> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        let judges = state.judges.iter();
        judges
            .map(|(name, judge)| (name.clone(), Arc::clone(judge)))
            .collect()
    }

    /// Records `labels` as the labels of each of `models` whose labels were
    /// pending, and compiles every policy that waited for them again. A model
    /// whose labels are known already keeps them, and is not checked again.
    pub(crate) fn labels_arrived(&self, models: &[ModelName], labels: &[Label]) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let State { facts, judges } = &mut *state;
        let mut arrived = Vec::new();
        for name in models {
            if facts.get(name).is_some_and(|m| m.labels.is_pending()) {
                facts.set_labels(name, labels.to_vec());
                arrived.push(name.clone());
            }
        }
        for (name, judge) in judges.iter_mut() {
            if judge.waits_for(&arrived) {
                let judge = Arc::make_mut(judge);
                judge.check_again(name, facts);
                judge.find_warnings(name, facts, &self.plans);
            }
        }
    }
}
