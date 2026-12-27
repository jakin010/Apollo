use super::{BulkLoad, Contact};
use crate::dto::{JudgeStatus, ModelLoad};

/// What a sample reads from the engine.
pub(crate) struct Inputs {
    /// The interactive tasks that run here.
    pub(crate) in_flight: usize,
    pub(crate) max_pending: usize,
    /// All slots, those interactive runs hold, and the interactive tasks that
    /// wait in the database and that this main may run.
    pub(crate) slots: (usize, usize, usize),
    pub(crate) bulk: BulkLoad,
    /// Memory in use over the cap, whatever work uses it, when both are known.
    pub(crate) memory: Option<f64>,
    pub(crate) degraded_at: f64,
    /// `None` when the database isn't shared.
    pub(crate) contact: Option<Contact>,
    pub(crate) models: Vec<ModelLoad>,
    pub(crate) judges: Vec<JudgeStatus>,
    pub(crate) generation: u64,
    pub(crate) restart_required: Vec<String>,
}

impl Inputs {
    /// Utilization as it is now, before smoothing: of the interactive work,
    /// running here and waiting in the shared line, or the memory, whichever
    /// is higher. Bulk work and judges count in neither
    /// but by the memory they use.
    pub(super) fn raw(&self) -> f64 {
        let (total, busy, waiting) = self.slots;
        let work = if self.max_pending > 0 {
            (self.in_flight + waiting) as f64 / self.max_pending as f64
        } else {
            (busy + waiting) as f64 / total.max(1) as f64
        };
        work.max(self.memory.unwrap_or(0.0))
    }
}
