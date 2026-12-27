use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::live::Live;

/// How many tasks this main holds with each model, for the models' own
/// `max_pending`. A task counts for every model of its plan until its
/// [`ModelHold`] drops. Clones share the counts.
#[derive(Clone, Default)]
pub(crate) struct ModelCounts(Arc<Mutex<HashMap<String, usize>>>);

/// Why a task can't get a [`ModelHold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoModel {
    /// One it needs isn't configured here.
    Missing,
    /// One it needs is at its `max_pending`.
    Full,
}

impl ModelCounts {
    /// Counts a task for each of `models`, when `live` has every one of
    /// `needed` and none of those is at its `max_pending` (0: no limit).
    /// Otherwise nothing is counted, and a missing model is named before a full
    /// one.
    pub(super) fn hold(
        &self, live: &Live, models: &[String], needed: &[String],
    ) -> Result<ModelHold, NoModel> {
        let mut held = self.held();
        let mut full = false;
        for label in needed {
            let (_, model) = live.worker(label).map_err(|_| NoModel::Missing)?;
            let limit = model.max_pending as usize;
            full |= limit > 0 && held.get(label).is_some_and(|n| *n >= limit);
        }
        if full {
            return Err(NoModel::Full);
        }
        for label in models {
            *held.entry(label.clone()).or_default() += 1;
        }
        drop(held);
        Ok(ModelHold {
            counts: self.clone(),
            models: models.to_vec(),
        })
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A task's place in the [`ModelCounts`], given back when it drops. The
/// default one counts for no model.
#[derive(Default)]
pub(crate) struct ModelHold {
    counts: ModelCounts,
    models: Vec<String>,
}

impl ModelHold {
    /// One of its own counts, for `models`.
    #[cfg(test)]
    pub(super) fn of(models: &[String]) -> Self {
        let counts = ModelCounts::default();
        for label in models {
            *counts.held().entry(label.clone()).or_default() += 1;
        }
        Self {
            counts,
            models: models.to_vec(),
        }
    }

    /// The models it counts for.
    pub(super) fn models(&self) -> &[String] {
        &self.models
    }
}

impl Drop for ModelHold {
    fn drop(&mut self) {
        let mut held = self.counts.held();
        for label in &self.models {
            if let Some(n) = held.get_mut(label) {
                *n -= 1;
                if *n == 0 {
                    held.remove(label);
                }
            }
        }
    }
}
