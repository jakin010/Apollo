use std::future::Future;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};

use super::contact::ContactState;
use super::{Inputs, LoadSnapshot};
use crate::Lifecycle;
use crate::dto::Database;

/// How often the load is sampled.
const PERIOD: Duration = Duration::from_secs(1);
/// How fast utilization falls: to about a third of a peak in 5 s.
const TAU: Duration = Duration::from_secs(5);
/// How far below `[health].degraded_at` utilization must fall to clear `load`.
pub(super) const HYSTERESIS: f64 = 0.15;
/// The shortest time `load` stays set or clear.
const DWELL: Duration = Duration::from_secs(10);

/// `raw`, or `prev` decayed over `dt`, whichever is higher, from 0 to 1.
pub(super) fn smooth(raw: f64, prev: f64, dt: Duration) -> f64 {
    let decayed = prev * (-dt.as_secs_f64() / TAU.as_secs_f64()).exp();
    raw.max(decayed).clamp(0.0, 1.0)
}

/// Where `load` clears for `degraded_at`: 0.15 below it, but no lower than
/// half of it, so a low `degraded_at` still clears.
pub(super) fn clears_below(degraded_at: f64) -> f64 {
    (degraded_at - HYSTERESIS).max(degraded_at / 2.0)
}

/// Degraded for load, held at least [`DWELL`] in each state.
#[derive(Debug, Default)]
pub(super) struct Overload {
    on: bool,
    /// When it last changed; `None` before the first change.
    since: Option<Instant>,
}

impl Overload {
    pub(super) fn step(&mut self, utilization: f64, degraded_at: f64, now: Instant) -> bool {
        let held = self
            .since
            .is_none_or(|at| now.saturating_duration_since(at) >= DWELL);
        let flip = if self.on {
            utilization < clears_below(degraded_at)
        } else {
            utilization >= degraded_at
        };
        if held && flip {
            self.on = !self.on;
            self.since = Some(now);
        }
        self.on
    }
}

/// What the sampler carries from one sample to the next.
#[derive(Debug, Default)]
pub(crate) struct Sampler {
    utilization: f64,
    last: Option<Instant>,
    overload: Overload,
    contact: ContactState,
}

impl Sampler {
    pub(crate) fn sample(&mut self, inputs: Inputs, now: Instant) -> LoadSnapshot {
        let dt = self
            .last
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        self.utilization = smooth(inputs.raw(), self.utilization, dt);
        self.last = Some(now);
        let overloaded = self
            .overload
            .step(self.utilization, inputs.degraded_at, now);
        let database = match inputs.contact {
            None => Database::NotShared,
            Some(contact) => self.contact.step(contact, std::time::Instant::now()),
        };
        let (slots_total, slots_busy, slots_waiting) = inputs.slots;
        LoadSnapshot {
            sampled_at: Some(now),
            utilization: self.utilization,
            in_flight: inputs.in_flight,
            max_pending: inputs.max_pending,
            slots_total,
            slots_busy,
            slots_waiting,
            memory: inputs.memory,
            overloaded,
            database,
            models: inputs.models,
            generation: inputs.generation,
            restart_required: inputs.restart_required,
        }
    }

    /// Publish a sample of `read` into `lc` now and every second after, going
    /// on from `self`.
    pub(crate) fn spawn<R, F>(mut self, lc: Lifecycle, mut read: R)
    where
        R: FnMut() -> F + Send + 'static,
        F: Future<Output = Inputs> + Send,
    {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(PERIOD);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let inputs = read().await;
                lc.set_load(self.sample(inputs, Instant::now()));
            }
        });
    }
}
