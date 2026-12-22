use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::Reservation;
use crate::error::{EngineError, Overload};
use crate::limits::memory;
use crate::live::Live;

/// The new path's admission: how many tasks are in flight, overall and per
/// model, and the reservations of the stored tasks that hold those places
/// until they finish. Clones share the counters.
#[derive(Clone, Default)]
pub(crate) struct Admission {
    counters: Arc<Counters>,
    held: Arc<Mutex<HashMap<String, Reservation>>>,
}

/// The places taken: tasks in flight, and per model the tasks that run it.
#[derive(Default)]
pub(super) struct Counters(Mutex<Taken>);

/// The counts of one moment: the tasks in flight, and per model that runs
/// any, the tasks that run it.
#[derive(Clone, Default)]
pub(crate) struct Taken {
    pub(crate) in_flight: usize,
    pub(crate) models: HashMap<String, usize>,
}

impl Counters {
    fn lock(&self) -> MutexGuard<'_, Taken> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self, models: &[String]) {
        let mut taken = self.lock();
        taken.take(models);
    }

    pub(super) fn give_back(&self, models: &[String]) {
        let mut taken = self.lock();
        taken.in_flight = taken.in_flight.saturating_sub(1);
        for label in models {
            if let Some(n) = taken.models.get_mut(label) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    taken.models.remove(label);
                }
            }
        }
    }
}

impl Taken {
    fn take(&mut self, models: &[String]) {
        self.in_flight += 1;
        for label in models {
            *self.models.entry(label.clone()).or_default() += 1;
        }
    }
}

impl Admission {
    /// A place for one more task that runs `models` (each named once):
    /// refused while memory in use is over `[app].max_memory`, while
    /// `[app].max_pending` tasks are in flight, or while one of the models
    /// has its own `max_pending` in flight. A refusal takes nothing.
    pub(crate) fn admit(&self, live: &Live, models: &[String]) -> Result<Reservation, EngineError> {
        Self::check_memory(live)?;
        // Held across the checks and the increments, so concurrent
        // submissions can't both take the last place.
        let mut taken = self.counters.lock();
        live.check_models(&taken.models, models)?;
        let max_pending = live.max_pending;
        if max_pending > 0 && taken.in_flight >= max_pending {
            return Err(EngineError::queue_full(taken.in_flight, max_pending));
        }
        taken.take(models);
        Ok(self.reservation(models))
    }

    /// A place for a task admitted before (resumed after a restart or taken
    /// over), whatever the limits say now.
    pub(crate) fn admit_resumed(&self, models: &[String]) -> Reservation {
        self.counters.take(models);
        self.reservation(models)
    }

    /// Keeps `reservation` for the stored task `task_id` until
    /// [`Admission::release`].
    pub(crate) fn hold(&self, task_id: &str, reservation: Reservation) {
        let replaced = self.held().insert(task_id.to_string(), reservation);
        drop(replaced);
    }

    /// Gives back the places task `task_id` holds; `false` when it holds
    /// none.
    pub(crate) fn release(&self, task_id: &str) -> bool {
        // Taken out first: dropping it locks the counters.
        let released = self.held().remove(task_id);
        released.is_some()
    }

    /// The places taken now, read under one lock, so the overall count and
    /// the models' agree.
    pub(crate) fn taken(&self) -> Taken {
        self.counters.lock().clone()
    }

    /// Tasks in flight.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.counters.lock().in_flight
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, Reservation>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reservation(&self, models: &[String]) -> Reservation {
        Reservation {
            counters: Arc::clone(&self.counters),
            models: models.to_vec(),
        }
    }

    fn check_memory(live: &Live) -> Result<(), EngineError> {
        let Some(limit) = live.max_memory_bytes else {
            return Ok(());
        };
        let Some(used) = memory::current_memory_bytes() else {
            return Ok(());
        };
        if used >= limit {
            const MIB: u64 = 1024 * 1024;
            return Err(EngineError::Overloaded {
                reason: Overload::Memory,
                message: format!(
                    "memory limit reached ({} MiB in use >= {} MiB cap)",
                    used / MIB,
                    limit / MIB
                ),
            });
        }
        Ok(())
    }
}
