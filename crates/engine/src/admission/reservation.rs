use std::sync::Arc;

use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;

use super::admission::Counters;

/// One admitted, unfinished task's [`Place`] in the admission counters. Given
/// back on drop, so every way a task ends (finished, failed, cancelled, or a
/// submission whose task could not be stored) releases it exactly once.
pub(crate) struct Reservation {
    pub(super) counters: Arc<Counters>,
    pub(super) place: Place,
}

/// What a task counts against.
pub(super) enum Place {
    /// An interactive Classify: one place overall and one under each of the
    /// models its plan runs.
    Interactive { models: Vec<String> },
    /// A bulk Classify.
    Bulk,
    /// A task of this judge.
    Judge(JudgeName),
}

impl Place {
    /// The place of a Classify of `class` that runs `models`.
    pub(super) fn classify(class: WorkClass, models: &[String]) -> Self {
        match class {
            WorkClass::Interactive => Self::Interactive {
                models: models.to_vec(),
            },
            WorkClass::Bulk => Self::Bulk,
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.counters.give_back(&self.place);
    }
}
