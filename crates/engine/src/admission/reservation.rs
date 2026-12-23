use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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
    /// A task of the judge `name`.
    Judge {
        name: JudgeName,
        /// Whether it counts as running. Changed only while the counters are
        /// locked.
        running: Arc<AtomicBool>,
    },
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

    /// The place of a task of the judge `name` that doesn't run yet.
    pub(super) fn judge(name: &JudgeName) -> Self {
        Self::Judge {
            name: name.clone(),
            running: Arc::default(),
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.counters.give_back(&self.place);
    }
}

/// A judge task counted as running, until this drops or its place is given
/// back, whichever comes first.
pub(crate) struct RunningMark {
    pub(super) counters: Arc<Counters>,
    pub(super) name: JudgeName,
    pub(super) running: Arc<AtomicBool>,
}

impl Drop for RunningMark {
    fn drop(&mut self) {
        self.counters.stop_running(&self.name, &self.running);
    }
}
