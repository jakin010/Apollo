use std::collections::BTreeMap;

use apollo_domain::model::DeviceSpec;

use super::budget_status::BudgetStatus;
use super::model_status::ModelStatus;
use super::{BlocklistStatus, JudgeStatus, StoredCounts};

/// The new path's engine state.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineStatus {
    /// The configured `[app].device`: the default of models without their
    /// own (each model's resolved device is in [`ModelStatus::device`]).
    pub device: DeviceSpec,
    /// Interactive tasks admitted and not finished.
    pub in_flight: usize,
    /// Backpressure limit on `in_flight` (`0` = unlimited).
    pub max_pending: usize,
    /// Bulk Classify tasks admitted and not finished; judge tasks are in
    /// `judges`.
    pub bulk_in_flight: usize,
    /// Backpressure limit on `bulk_in_flight` (`0` = unlimited).
    pub max_pending_bulk: usize,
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
