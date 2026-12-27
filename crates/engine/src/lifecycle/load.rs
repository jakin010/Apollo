//! The load sampler: what `/load`, the probes and the HAProxy agent read,
//! sampled from the new path's parts into the [`Lifecycle`](super::Lifecycle).

use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};

use super::Engine;
use super::engine::Inner;
use crate::admission::LineNumbers;
use crate::dto::{ModelLoad, Preload};
use crate::limits::memory;
use crate::load_signal::{BulkLoad, Contact, Inputs, Sampler};
use crate::status::StatusReader;

/// How often the load is sampled.
const PERIOD: Duration = Duration::from_secs(1);

impl Engine {
    /// Publishes a first sample now, without memory, then one every second
    /// until the last clone is dropped.
    pub(super) fn spawn_load(&self) {
        let started = std::time::Instant::now();
        let mut sampler = Sampler::default();
        let first = sampler.sample(self.load_inputs(None, started), Instant::now());
        self.inner.lifecycle.set_load(first);
        let lifecycle = self.inner.lifecycle.clone();
        // Weak, so the sampler keeps nothing alive.
        let inner: Weak<Inner> = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(PERIOD);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                let engine = Engine { inner };
                let inputs = engine
                    .read_load(memory::current_memory_bytes, started)
                    .await;
                drop(engine);
                lifecycle.set_load(sampler.sample(inputs, Instant::now()));
            }
        });
    }

    /// What the sampler reads, with memory in use from `probe`, which runs
    /// only when there is a memory cap to compare it with: it is a system
    /// call (on Linux it reads every mapping of the process), so it is kept
    /// off the runtime too.
    pub(super) async fn read_load<P>(&self, probe: P, started: std::time::Instant) -> Inputs
    where
        P: FnOnce() -> Option<u64> + Send + 'static,
    {
        let used = match self.live().max_memory_bytes {
            Some(cap) if cap > 0 => tokio::task::spawn_blocking(probe).await.ok().flatten(),
            _ => None,
        };
        self.load_inputs(used, started)
    }

    /// What the sampler reads, with `memory_used` bytes in use: the
    /// interactive tasks that run here, overall and by model, the pinned
    /// models' first loads, and on a shared database the contact with it,
    /// counted as in touch since `started` until a call to it first answers or
    /// fails, the `[app].max_concurrent` run slots and what interactive runs
    /// take of them, what waits in the database as it was counted last, however
    /// long ago, the bulk work apart, and the judges as [`Engine::status`] shows
    /// them.
    pub(super) fn load_inputs(
        &self, memory_used: Option<u64>, started: std::time::Instant,
    ) -> Inputs {
        let inner = &self.inner;
        let live = self.live();
        let memory = match (memory_used, live.max_memory_bytes) {
            (Some(used), Some(cap)) if cap > 0 => Some(used as f64 / cap as f64),
            _ => None,
        };
        let contact = inner.store.several_mains().then(|| {
            let (connected_since, last_ok) = inner.scheduler.contact().times(started);
            Contact {
                connected_since,
                last_ok,
                // `[database]` is restart-only: the lease the scheduler claims for.
                lease: Duration::from_secs(live.config.database.lease_secs.max(1).into()),
            }
        });
        let taken = inner.scheduler.admission().taken();
        let models = live
            .config
            .models
            .iter()
            .filter_map(|(label, config)| {
                let worker = live.workers.get(label)?;
                let preload = if !config.keep_in_memory {
                    Preload::Lazy
                } else if worker.snapshot().loaded {
                    Preload::Loaded
                } else if inner.preloads.loading_now(label) {
                    Preload::Loading
                } else {
                    Preload::Failed
                };
                Some(ModelLoad {
                    label: label.clone(),
                    pinned: config.keep_in_memory,
                    preload,
                    admitted: taken.models.get(label).copied().unwrap_or(0),
                    max_pending: config.max_pending as usize,
                })
            })
            .collect();
        let line = inner.scheduler.line_counts().numbers();
        let slots = inner.scheduler.run_slots().snapshot();
        let counters = inner.metrics.counters();
        let judges = StatusReader::new(&live, taken.clone(), &inner.blocklists, counters)
            .with_line(line.clone())
            .with_secret_watch(self.secret_watch())
            .judges();
        Inputs {
            in_flight: taken.in_flight,
            max_pending: live.max_pending,
            slots: (
                slots.total,
                slots.interactive,
                line.as_ref().map_or(0, |line| line.interactive),
            ),
            bulk: BulkLoad {
                in_flight: taken.bulk,
                waiting: line.as_ref().map_or(0, |line| line.bulk),
                max_pending: live.max_pending_bulk,
                slots_busy: slots.bulk,
                slots_waiting: line.as_ref().map_or(0, LineNumbers::waiting_for_bulk),
            },
            memory,
            degraded_at: live.config.health.degraded_at,
            contact,
            models,
            judges,
            generation: live.generation,
            restart_required: live.restart_required.clone(),
        }
    }
}
