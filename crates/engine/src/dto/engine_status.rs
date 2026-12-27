use std::collections::BTreeMap;

use apollo_domain::model::DeviceSpec;

use super::budget_status::BudgetStatus;
use super::model_status::ModelStatus;
use super::{BlocklistStatus, JudgeStatus, PlaceStatus, StoredCounts};

/// The new path's engine state.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineStatus {
    /// The configured `[app].device`: the default of models without their
    /// own (each model's resolved device is in [`ModelStatus::device`]).
    pub device: DeviceSpec,
    /// The interactive tasks that run here.
    pub in_flight: usize,
    /// The interactive tasks that wait in the database and that this instance
    /// may run, whichever instance accepted them. Like `bulk_waiting` as last
    /// counted, normally within a second; 0 before the first count.
    pub waiting: usize,
    /// The limit on `waiting` (`0` = unlimited).
    pub max_pending: usize,
    /// The bulk Classify tasks that run here; judge tasks are in `judges`.
    pub bulk_in_flight: usize,
    /// The bulk Classify tasks that wait in the database and that this
    /// instance may run.
    pub bulk_waiting: usize,
    /// The limit on `bulk_waiting` (`0` = unlimited).
    pub max_pending_bulk: usize,
    /// What waits per place: `any` and `main` always, and `other` for work at a
    /// place this config doesn't name, when there is some.
    pub places: Vec<PlaceStatus>,
    /// Memory the process is using (`phys_footprint` on macOS, the resident
    /// set size elsewhere), when the platform reports it.
    pub memory_bytes: Option<u64>,
    /// Soft memory cap (`[app].max_memory`), when set: the runtime gate.
    pub max_memory_bytes: Option<u64>,
    pub models: Vec<ModelStatus>,
    /// One per memory pool.
    pub budgets: Vec<BudgetStatus>,
    /// One per list the models match against, in name order.
    pub blocklists: Vec<BlocklistStatus>,
    /// The configured judges, in name order.
    pub judges: Vec<JudgeStatus>,
    /// The plans a failed `stop_if` check disabled, by name, each with the
    /// reason.
    pub disabled_plans: BTreeMap<String, String>,
    /// Settings the last reload kept at their running values until a
    /// restart.
    pub restart_required: Vec<String>,
    /// The task counts and undelivered FINISHED events in the database;
    /// `None` when they weren't read, or not in time.
    pub stored: Option<StoredCounts>,
}
