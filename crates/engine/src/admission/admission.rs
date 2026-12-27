use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;

use super::reservation::Place;
use super::{LineNumbers, Reservation, RunningMark};
use crate::error::{EngineError, Overload};
use crate::limits::memory;
use crate::live::Live;

/// What this main runs, for its status and load: interactive tasks overall and
/// per model, bulk ones and each judge's apart. It limits nothing:
/// [`LineCounts`](super::LineCounts) does. Clones share the counters.
#[derive(Clone, Default)]
pub(crate) struct Admission {
    counters: Arc<Counters>,
    /// By task id.
    held: Arc<Mutex<HashMap<String, Reservation>>>,
}

/// The places taken, all behind one lock.
#[derive(Default)]
pub(super) struct Counters(Mutex<Taken>);

/// The counts of one moment: the interactive tasks, per model that runs any,
/// those that run it, the bulk Classify tasks, and per judge that has any, its
/// places.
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
    /// With what waits in the database, as `numbers` has it.
    pub(crate) fn with_waiting(mut self, numbers: Option<&LineNumbers>) -> Self {
        let Some(numbers) = numbers else {
            return self;
        };
        self.in_flight += numbers.interactive;
        self.bulk += numbers.bulk;
        for (name, judge) in &numbers.judges {
            if judge.waiting > 0 {
                self.judges.entry(name.clone()).or_default().held += judge.waiting;
            }
        }
        self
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
    /// Counts the run of `task_id` under the claim `token`, a task of `judge` or
    /// else a Classify of `class` that runs `models` (each named once), until
    /// [`Admission::release`] or [`Admission::release_claim`].
    pub(crate) fn enter(
        &self, task_id: &str, token: &str, class: WorkClass, judge: Option<&JudgeName>,
        models: &[String],
    ) {
        let place = match judge {
            Some(name) => Place::judge(name),
            None => Place::classify(class, models),
        };
        self.counters.lock().take(&place);
        let reservation = Reservation {
            counters: Arc::clone(&self.counters),
            token: token.to_string(),
            place,
        };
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

    /// Gives back the places that the run of task `task_id` under the claim
    /// `token` holds. A later run of the task keeps its own.
    pub(crate) fn release_claim(&self, task_id: &str, token: &str) {
        let released = {
            let mut held = self.held();
            let is_its = held.get(task_id).is_some_and(|r| r.token == token);
            is_its.then(|| held.remove(task_id))
        };
        // Dropping it locks the counters.
        drop(released);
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

    /// Refuses new work while memory in use is over `[app].max_memory`.
    pub(crate) fn check_memory(live: &Live) -> Result<(), EngineError> {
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
