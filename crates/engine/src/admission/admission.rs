use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;

use super::reservation::Place;
use super::{Reservation, RunningMark};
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
/// judge that has any, its places.
#[derive(Clone, Default)]
pub(crate) struct Taken {
    pub(crate) in_flight: usize,
    pub(crate) models: HashMap<String, usize>,
    pub(crate) bulk: usize,
    pub(crate) judges: HashMap<JudgeName, JudgePlaces>,
}

/// The unfinished tasks of one judge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct JudgePlaces {
    pub(crate) held: usize,
    /// Those of `held` whose judge is judging (see [`Admission::start_running`]).
    pub(crate) running: usize,
}

impl JudgePlaces {
    /// Those not judged yet, one that is screening included.
    pub(crate) fn queued(self) -> usize {
        self.held.saturating_sub(self.running)
    }
}

impl Counters {
    fn lock(&self) -> MutexGuard<'_, Taken> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn give_back(&self, place: &Place) {
        self.lock().give_back(place);
    }

    pub(super) fn stop_running(&self, name: &JudgeName, running: &AtomicBool) {
        self.lock().stop_running(name, running);
    }
}

impl Taken {
    /// Whether interactive tasks take all of `[app].max_pending`.
    pub(crate) fn interactive_full(&self, live: &Live) -> bool {
        live.max_pending > 0 && self.in_flight >= live.max_pending
    }

    /// The places of the judge `name`.
    pub(crate) fn of_judge(&self, name: &JudgeName) -> JudgePlaces {
        self.judges.get(name).copied().unwrap_or_default()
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
            Place::Judge { name, .. } => self.judges.entry(name.clone()).or_default().held += 1,
        }
    }

    fn give_back(&mut self, place: &Place) {
        match place {
            Place::Interactive { models } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                for label in models {
                    if let Some(n) = self.models.get_mut(label) {
                        *n = n.saturating_sub(1);
                        if *n == 0 {
                            self.models.remove(label);
                        }
                    }
                }
            }
            Place::Bulk => self.bulk = self.bulk.saturating_sub(1),
            Place::Judge { name, running } => {
                self.stop_running(name, running);
                if let Some(places) = self.judges.get_mut(name) {
                    places.held = places.held.saturating_sub(1);
                    if places.held == 0 {
                        self.judges.remove(name);
                    }
                }
            }
        }
    }

    /// Counts the place `running` belongs to, one of the judge `name`, as
    /// running; `false` when it was already.
    fn start_running(&mut self, name: &JudgeName, running: &AtomicBool) -> bool {
        let started = !running.swap(true, Ordering::Relaxed);
        if started {
            self.judges.entry(name.clone()).or_default().running += 1;
        }
        started
    }

    /// Takes [`Taken::start_running`] back, unless that was done already.
    fn stop_running(&mut self, name: &JudgeName, running: &AtomicBool) {
        if running.swap(false, Ordering::Relaxed)
            && let Some(places) = self.judges.get_mut(name)
        {
            places.running = places.running.saturating_sub(1);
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
        let unfinished = taken.of_judge(name).held;
        let limit = judge.max_queued as usize;
        if unfinished >= limit {
            return Err(EngineError::judge_full(name, unfinished, limit));
        }
        Ok(self.take(&mut taken, Place::judge(name)))
    }

    /// Whether `judge`, named `name`, has as many unfinished tasks here as it
    /// may.
    pub(crate) fn judge_full(&self, name: &JudgeName, judge: &Judge) -> bool {
        self.counters.lock().of_judge(name).held >= judge.max_queued as usize
    }

    /// A place for a Classify of `class` admitted before (resumed after a
    /// restart or taken over), whatever the limits say now.
    pub(crate) fn admit_resumed(&self, class: WorkClass, models: &[String]) -> Reservation {
        self.take(&mut self.counters.lock(), Place::classify(class, models))
    }

    /// [`Admission::admit_resumed`] for a task of the judge `name`, which may
    /// not be configured here.
    pub(crate) fn admit_resumed_judge(&self, name: &JudgeName) -> Reservation {
        self.take(&mut self.counters.lock(), Place::judge(name))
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

    /// Counts the judge task `task_id` as running, no longer as queued, until
    /// the mark drops or the task's place is given back. `None` when it holds
    /// no place here or is marked already.
    pub(crate) fn start_running(&self, task_id: &str) -> Option<RunningMark> {
        // Locked until the end, so the place can't be given back meanwhile.
        let held = self.held();
        let Place::Judge { name, running } = &held.get(task_id)?.place else {
            return None;
        };
        let started = self.counters.lock().start_running(name, running);
        started.then(|| RunningMark {
            counters: Arc::clone(&self.counters),
            name: name.clone(),
            running: Arc::clone(running),
        })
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
