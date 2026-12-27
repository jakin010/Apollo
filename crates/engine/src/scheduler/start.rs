#[cfg(test)]
use apollo_domain::task::WorkClass;
use tokio::sync::OwnedRwLockReadGuard;

use super::RunSlot;
#[cfg(test)]
use super::RunSlots;
use super::model_counts::ModelHold;

/// What a run needs before its task is held, and keeps until it has ended. The
/// slot goes last: it wakes the search for the next task, which may need the
/// models.
pub(crate) struct Start {
    pub(super) models: ModelHold,
    /// A submission stores the task: a stop waits for it (see
    /// [`Scheduler::hand_back_within`](super::Scheduler::hand_back_within)).
    pub(super) storing: Option<OwnedRwLockReadGuard<()>>,
    _slot: RunSlot,
}

impl Start {
    pub(super) fn new(slot: RunSlot, models: ModelHold) -> Self {
        Self {
            models,
            storing: None,
            _slot: slot,
        }
    }

    /// A slot of as many as there can be, and no models.
    #[cfg(test)]
    pub(crate) fn unlimited() -> Self {
        Self::with_models(&[])
    }

    /// [`Start::unlimited`], counted for `models` in counts of its own.
    #[cfg(test)]
    pub(super) fn with_models(models: &[String]) -> Self {
        let slot = RunSlots::unlimited().taken_for(WorkClass::Interactive);
        Self::new(slot, ModelHold::of(models))
    }
}
