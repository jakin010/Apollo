//! What the load sampler reads from the engine.

use std::sync::atomic::Ordering;

use tokio::time::Instant;

use crate::dto::{ModelLoad, Preload};
use crate::load::{Contact, Inputs, Sampler, spawn_sampler};
use crate::{Engine, memory};

impl Engine {
    /// Publish a first sample now, without memory, then sample every second.
    pub(crate) fn spawn_load(&self) {
        let mut sampler = Sampler::default();
        let first = sampler.sample(self.load_inputs(None), Instant::now());
        self.inner.lifecycle.set_load(first);
        let engine = self.clone();
        spawn_sampler(self.inner.lifecycle.clone(), sampler, move || {
            let engine = engine.clone();
            async move { engine.read_load(memory::current_memory_bytes).await }
        });
    }

    /// What the sampler reads, with memory in use from `probe`, which runs
    /// only when there is a memory cap to compare it with: it is a system
    /// call (on Linux it reads every mapping of the process), so it is kept
    /// off the runtime too.
    pub(crate) async fn read_load<P>(&self, probe: P) -> Inputs
    where
        P: FnOnce() -> Option<u64> + Send + 'static,
    {
        let used = match self.live().max_memory_bytes {
            Some(cap) if cap > 0 => tokio::task::spawn_blocking(probe).await.ok().flatten(),
            _ => None,
        };
        self.load_inputs(used)
    }

    /// What the sampler reads, with `memory_used` bytes in use.
    pub(crate) fn load_inputs(&self, memory_used: Option<u64>) -> Inputs {
        let inner = &self.inner;
        let live = self.live();
        let memory = match (memory_used, live.max_memory_bytes) {
            (Some(used), Some(cap)) if cap > 0 => Some(used as f64 / cap as f64),
            _ => None,
        };
        let contact = inner.storage.shared().then(|| Contact {
            connected_since: *inner
                .connected_since
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            last_ok: self.last_ok(),
            lease: inner.lease_ttl,
        });
        let admitted = inner
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let models = live
            .config
            .models
            .iter()
            .filter_map(|(label, cfg)| {
                let handle = live.registry.get(label)?;
                let preload = if !cfg.keep_in_memory {
                    Preload::Lazy
                } else if handle.snapshot().loaded {
                    Preload::Loaded
                } else if handle.preload_attempted() {
                    Preload::Failed
                } else {
                    Preload::Loading
                };
                Some(ModelLoad {
                    label: label.clone(),
                    pinned: cfg.keep_in_memory,
                    preload,
                    admitted: admitted.get(label).copied().unwrap_or(0),
                    max_pending: cfg.max_pending as usize,
                })
            })
            .collect();
        Inputs {
            in_flight: inner.in_flight.load(Ordering::SeqCst),
            max_pending: live.max_pending,
            slots: inner.gate.snapshot(),
            memory,
            degraded_at: live.config.health.degraded_at,
            contact,
            models,
            generation: live.generation,
            restart_required: live.restart_required.clone(),
        }
    }
}
