use tokio::time::Instant;

use crate::dto::{Database, JudgeStatus, ModelLoad};

/// The reasons an instance can be degraded, in the order they are listed.
pub const DEGRADED: [&str; 2] = ["load", "database"];

/// The latest sample, as the lifecycle holds it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadSnapshot {
    /// When it was taken; `None` until the engine takes the first.
    pub sampled_at: Option<Instant>,
    /// 0 to 1: how close the instance is to refusing interactive work.
    pub utilization: f64,
    /// The interactive tasks that run here.
    pub in_flight: usize,
    /// `[app].max_pending`; 0 = no limit.
    pub max_pending: usize,
    /// Concurrency slots: all of them, those interactive runs hold, and the
    /// interactive tasks that wait in the database for one here or on another
    /// main.
    pub slots_total: usize,
    pub slots_busy: usize,
    pub slots_waiting: usize,
    pub bulk: BulkLoad,
    /// Memory in use over `[app].max_memory`, whatever work uses it, when both
    /// are known.
    pub memory: Option<f64>,
    /// Degraded for load: utilization reached `[health].degraded_at`.
    pub overloaded: bool,
    pub database: Database,
    /// The models with a worker.
    pub models: Vec<ModelLoad>,
    /// The judges configured now.
    pub judges: Vec<JudgeStatus>,
    /// The running config's generation, and the changed settings that wait
    /// for a restart.
    pub generation: u64,
    pub restart_required: Vec<String>,
}

/// The bulk work of a sample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkLoad {
    /// The bulk Classify tasks that run here; judges have limits of their own.
    pub in_flight: usize,
    /// The bulk Classify tasks that wait in the database.
    pub waiting: usize,
    /// `[app].max_pending_bulk`; 0 = no limit.
    pub max_pending: usize,
    /// The slots that bulk Classify tasks and judges hold, and their tasks
    /// that wait in the database for one.
    pub slots_busy: usize,
    pub slots_waiting: usize,
}

impl LoadSnapshot {
    /// `max_pending` less the interactive tasks that run here or wait: the work
    /// left until the utilization is 1. `None` without a `max_pending`.
    pub fn free(&self) -> Option<usize> {
        let work = self.in_flight + self.slots_waiting;
        (self.max_pending > 0).then(|| self.max_pending.saturating_sub(work))
    }

    /// Why it is degraded, from [`DEGRADED`]; empty when it isn't.
    pub fn degraded(&self) -> Vec<&'static str> {
        let on = [self.overloaded, self.database.is_stale()];
        DEGRADED
            .into_iter()
            .zip(on)
            .filter_map(|(reason, on)| on.then_some(reason))
            .collect()
    }

    /// Whether an instance that is `ready` (or not) is also strictly ready:
    /// in touch with the database, or it isn't shared. What
    /// `/readyz/strict` answers.
    pub fn ready_strict(&self, ready: bool) -> bool {
        ready && !self.database.is_stale()
    }

    /// The weight for load balancers, for an instance that is `ready` (or
    /// not): 0 when not ready, 1 while the database is stale, otherwise from
    /// utilization.
    pub fn weight(&self, ready: bool) -> u32 {
        if !ready {
            0
        } else if self.database.is_stale() {
            1
        } else {
            weight(self.utilization)
        }
    }
}

/// `100·(1−u)` in steps of 5, from 1 to 100.
pub(super) fn weight(utilization: f64) -> u32 {
    let w = 5.0 * (20.0 * (1.0 - utilization)).round();
    w.clamp(1.0, 100.0) as u32
}
