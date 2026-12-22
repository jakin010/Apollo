use std::sync::Arc;

use apollo_domain::task::WorkClass;

use super::admission::Counters;

/// One admitted, unfinished task's share of the admission counters: one
/// place among those of its class and, for interactive work, one per model
/// its plan runs. Given back on drop, so every way a task ends (finished,
/// failed, cancelled, or a submission whose task could not be stored)
/// releases it exactly once.
pub(crate) struct Reservation {
    pub(super) counters: Arc<Counters>,
    pub(super) class: WorkClass,
    pub(super) models: Vec<String>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.counters.give_back(self.class, &self.models);
    }
}
