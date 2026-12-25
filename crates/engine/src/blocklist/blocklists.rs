use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use apollo_config::{Config, ModelConfig};
use apollo_domain::model::ModelName;

use super::{ListHandle, RunList};
use crate::error::EngineError;
use crate::ext::ModelConfigExt;

/// The lists this instance keeps copies of.
#[derive(Default)]
pub(crate) struct Blocklists(Mutex<BTreeMap<String, Arc<ListHandle>>>);

impl Blocklists {
    /// The handle of list `name`, made on first use.
    pub(crate) fn handle(&self, name: &str) -> Arc<ListHandle> {
        Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(name.to_string())
                .or_insert_with(|| Arc::new(ListHandle::new(name))),
        )
    }

    /// The copy of the list model `label` (configured as `model`) matches
    /// against, for one run of it: `None` for a model without a database
    /// list; unavailable while the list hasn't loaded, so the input isn't
    /// matched against nothing.
    pub(crate) fn run_list(
        &self, model: &ModelConfig, label: &str,
    ) -> Result<Option<RunList>, EngineError> {
        let Some(list) = model.database_list() else {
            return Ok(None);
        };
        match self.handle(list).copy() {
            Some(copy) => Ok(Some(RunList {
                model: Arc::new(model.clone()),
                copy,
            })),
            None => Err(EngineError::model_unavailable(format!(
                "model '{label}': its blocklist '{list}' hasn't loaded from the database yet"
            ))),
        }
    }

    /// The copies of the database lists that a judge needs of `models`, by
    /// model. A model without a database list, or not in `config`, has none.
    pub(crate) fn run_lists<'a>(
        &self, config: &Config, models: impl Iterator<Item = &'a ModelName>,
    ) -> Result<BTreeMap<ModelName, RunList>, EngineError> {
        let mut lists = BTreeMap::new();
        for name in models {
            let Some(model) = config.models.get(name.as_str()) else {
                continue;
            };
            let Some(list) = model.database_list().filter(|_| !lists.contains_key(name)) else {
                continue;
            };
            let taken = self.run_list(model, name.as_str()).map_err(|_| {
                EngineError::JudgeUnavailable(format!("blocklist `{list}` isn't loaded"))
            })?;
            lists.extend(taken.map(|taken| (name.clone(), taken)));
        }
        Ok(lists)
    }

    /// Drop the copies of the lists `keep` is false for.
    pub(crate) fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|name, _| keep(name));
    }
}
