use super::Contact;
use crate::admission::Admission;
use crate::dto::ModelLoad;

/// What a sample reads from the engine.
pub(crate) struct Inputs {
    pub(crate) in_flight: usize,
    pub(crate) max_pending: usize,
    /// `(total, busy, waiting)` slots.
    pub(crate) slots: (usize, usize, usize),
    /// Memory in use over the cap, when both are known.
    pub(crate) memory: Option<f64>,
    pub(crate) degraded_at: f64,
    /// `None` when the database isn't shared.
    pub(crate) contact: Option<Contact>,
    pub(crate) models: Vec<ModelLoad>,
    pub(crate) generation: u64,
    pub(crate) restart_required: Vec<String>,
}

impl Inputs {
    /// These inputs with the new path's tasks in flight added, overall and
    /// to each model's count, so the figures cover both paths while they
    /// run side by side.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the new engine's sampler reads it")
    )]
    pub(crate) fn with_admission(mut self, admission: &Admission) -> Self {
        self.in_flight += admission.in_flight();
        let admitted = admission.admitted();
        for model in &mut self.models {
            model.admitted += admitted.get(&model.label).copied().unwrap_or(0);
        }
        self
    }

    /// Utilization as it is now, before smoothing.
    pub(super) fn raw(&self) -> f64 {
        let work = if self.max_pending > 0 {
            self.in_flight as f64 / self.max_pending as f64
        } else {
            let (total, busy, waiting) = self.slots;
            (busy + waiting) as f64 / total.max(1) as f64
        };
        work.max(self.memory.unwrap_or(0.0))
    }
}
