use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;

use super::Reservation;
use super::reservation::Place;
use crate::error::{EngineError, Overload};
use crate::judge::Judge;
use crate::limits::memory;
use crate::live::Live;

/// The new path's admission: how many tasks are in flight, interactive ones
/// overall and per model, bulk ones and each judge's apart, and the
/// reservations of the stored tasks that hold those places until they finish.
/// Clones share the counters.
#[derive(Clone, Default)]
pub(crate) struct Admission {
    counters: Arc<Counters>,
    held: Arc<Mutex<HashMap<String, Reservation>>>,
}

/// The places taken, all behind one lock.
#[derive(Default)]
pub(super) struct Counters(Mutex<Taken>);

/// The counts of one moment: the interactive tasks in flight, per model that
/// runs any, those that run it, the bulk Classify tasks in flight, and per
/// judge that has any, its unfinished tasks.
#[derive(Clone, Default)]
pub(crate) struct Taken {
    pub(crate) in_flight: usize,
    pub(crate) models: HashMap<String, usize>,
    pub(crate) bulk: usize,
    pub(crate) judges: HashMap<JudgeName, usize>,
}

impl Counters {
    fn lock(&self) -> MutexGuard<'_, Taken> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn give_back(&self, place: &Place) {
        self.lock().give_back(place);
    }
}

impl Taken {
    /// Whether interactive tasks take all of `[app].max_pending`.
    pub(crate) fn interactive_full(&self, live: &Live) -> bool {
        live.max_pending > 0 && self.in_flight >= live.max_pending
    }

    /// The unfinished tasks of the judge `name`.
    fn of_judge(&self, name: &JudgeName) -> usize {
        self.judges.get(name).copied().unwrap_or(0)
    }

    fn take(&mut self, place: &Place) {
        match place {
            Place::Interactive { models } => {
                self.in_flight += 1;
                for label in models {
                    *self.models.entry(label.clone()).or_default() += 1;
                }
            }
            Place::Bulk => self.bulk += 1,
            Place::Judge(name) => *self.judges.entry(name.clone()).or_default() += 1,
        }
    }

    fn give_back(&mut self, place: &Place) {
        match place {
            Place::Interactive { models } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                for label in models {
                    Self::take_one_off(&mut self.models, label);
                }
            }
            Place::Bulk => self.bulk = self.bulk.saturating_sub(1),
            Place::Judge(name) => Self::take_one_off(&mut self.judges, name),
        }
    }

    /// Counts one less under `key`, which isn't listed at 0.
    fn take_one_off<K: Eq + Hash>(counts: &mut HashMap<K, usize>, key: &K) {
        if let Some(n) = counts.get_mut(key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                counts.remove(key);
            }
        }
    }
}

impl Admission {
    /// A place for one more Classify of `class` that runs `models` (each named
    /// once): refused while memory in use is over `[app].max_memory`.
    /// Interactive work is also refused while `[app].max_pending` such tasks
    /// are in flight, or while one of the models has its own `max_pending`
    /// in flight; bulk work only while `max_pending_bulk` bulk tasks are. A
    /// refusal takes nothing.
    pub(crate) fn admit(
        &self, live: &Live, class: WorkClass, models: &[String],
    ) -> Result<Reservation, EngineError> {
        Self::check_memory(live)?;
        // Held across the checks and the increments, so concurrent
        // submissions can't both take the last place.
        let mut taken = self.counters.lock();
        match class {
            WorkClass::Interactive => {
                live.check_models(&taken.models, models)?;
                if taken.interactive_full(live) {
                    return Err(EngineError::queue_full(taken.in_flight, live.max_pending));
                }
            }
            WorkClass::Bulk => {
                let limit = live.max_pending_bulk;
                if limit > 0 && taken.bulk >= limit {
                    return Err(EngineError::bulk_queue_full(taken.bulk, limit));
                }
            }
        }
        Ok(self.take(&mut taken, Place::classify(class, models)))
    }

    /// A place for one more task of `judge`, named `name`: refused while
    /// memory in use is over `[app].max_memory`, or while the judge has its
    /// `max_queued` unfinished tasks here, running ones included. No other
    /// limit holds for it. A refusal takes nothing.
    pub(crate) fn admit_judge(
        &self, live: &Live, name: &JudgeName, judge: &Judge,
    ) -> Result<Reservation, EngineError> {
        Self::check_memory(live)?;
        let mut taken = self.counters.lock();
        let unfinished = taken.of_judge(name);
        let limit = judge.max_queued as usize;
        if unfinished >= limit {
            return Err(EngineError::judge_full(name, unfinished, limit));
        }
        Ok(self.take(&mut taken, Place::Judge(name.clone())))
    }

    /// Whether `judge`, named `name`, has as many unfinished tasks here as it
    /// may.
    pub(crate) fn judge_full(&self, name: &JudgeName, judge: &Judge) -> bool {
        self.counters.lock().of_judge(name) >= judge.max_queued as usize
    }

    /// A place for a Classify of `class` admitted before (resumed after a
    /// restart or taken over), whatever the limits say now.
    pub(crate) fn admit_resumed(&self, class: WorkClass, models: &[String]) -> Reservation {
        self.take(&mut self.counters.lock(), Place::classify(class, models))
    }

    /// [`Admission::admit_resumed`] for a task of the judge `name`, which may
    /// not be configured here.
    pub(crate) fn admit_resumed_judge(&self, name: &JudgeName) -> Reservation {
        self.take(&mut self.counters.lock(), Place::Judge(name.clone()))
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

    /// The places taken now, read under one lock, so all of them are of one
    /// moment.
    pub(crate) fn taken(&self) -> Taken {
        self.counters.lock().clone()
    }

    /// Interactive tasks in flight.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.counters.lock().in_flight
    }

    fn held(&self) -> MutexGuard<'_, HashMap<String, Reservation>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `place` in `taken`, the locked counters.
    fn take(&self, taken: &mut Taken, place: Place) -> Reservation {
        taken.take(&place);
        Reservation {
            counters: Arc::clone(&self.counters),
            place,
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
