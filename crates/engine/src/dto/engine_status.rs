use std::collections::BTreeMap;

use apollo_domain::model::DeviceSpec;

use super::BlocklistStatus;
use super::budget_status::BudgetStatus;
use super::model_status::ModelStatus;

/// The new path's engine state.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EngineStatus {
    /// The configured `[app].device`: the default of models without their
    /// own (each model's resolved device is in [`ModelStatus::device`]).
    pub(crate) device: DeviceSpec,
    /// Tasks admitted and not finished.
    pub(crate) in_flight: usize,
    /// Backpressure limit on `in_flight` (`0` = unlimited).
    pub(crate) max_pending: usize,
    /// Memory the process is using (`phys_footprint` on macOS, the resident
    /// set size elsewhere), when the platform reports it.
    pub(crate) memory_bytes: Option<u64>,
    /// Soft memory cap (`[app].max_memory`), when set: the runtime gate.
    pub(crate) max_memory_bytes: Option<u64>,
    pub(crate) models: Vec<ModelStatus>,
    /// One per memory pool.
    pub(crate) budgets: Vec<BudgetStatus>,
    /// One per list the models match against, in name order.
    pub(crate) blocklists: Vec<BlocklistStatus>,
    /// The plans a failed `stop_if` check disabled, by name, each with the
    /// reason.
    pub(crate) disabled_plans: BTreeMap<String, String>,
    /// Settings the last reload kept at their running values until a
    /// restart.
    pub(crate) restart_required: Vec<String>,
}
