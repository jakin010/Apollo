use apollo_domain::plan::Plan;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{SkipReason, StepResult, Task, TaskKind};
use apollo_domain::value::Value;
use apollo_storage::dto::Update;

/// A task's results as the store holds them: one [`Update`] per slot, in
/// slot order.
pub(super) struct StoredResults(Vec<(Slot, Update)>);

impl StoredResults {
    pub(super) fn new(stored: Vec<(Slot, Update)>) -> Self {
        Self(stored)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Sets `task`'s results from these, in the order of `plan`, the plan its
    /// revision names: by step, then by unit, fields before parts. Only slots
    /// written so far are results, as a watch's progress counts them. A step's
    /// `from` comes from the plan, a scan's `segments` from its value, and
    /// `stopped_by` from the step a `Skipped(Gated)` result names; a judge's
    /// gates stop one unit, not the task, so its `stopped_by` stays unset. A
    /// slot of a step the plan lacks can't be stored (a revision is the hash
    /// of its plan) and is left out.
    pub(super) fn apply_to(self, task: &mut Task, plan: &Plan) {
        let mut placed: Vec<(usize, StepResult)> = self
            .0
            .into_iter()
            .filter_map(|(slot, update)| {
                let Slot::Unit { unit, step: name } = slot;
                let (index, step) = plan
                    .steps()
                    .enumerate()
                    .find(|(_, step)| step.name == name)?;
                let mut result = StepResult::queued(unit, name, update.model, step.from.clone());
                result.state = update.state;
                result.segments = match &update.value {
                    Some(Value::Scan(scan)) => scan.segments.clone(),
                    _ => Vec::new(),
                };
                result.value = update.value;
                result.triggered = update.triggered;
                result.mr1 = update.mr1;
                result.error = update.error;
                result.low_quality = update.low_quality;
                result.content_hash = update.content_hash;
                result.complete = update.complete;
                result.basis = update.basis;
                result.retries = update.retries;
                Some((index, result))
            })
            .collect();
        // Stable: a step's fields stay in slot order, and so do its parts.
        placed.sort_by_key(|(index, result)| (*index, matches!(result.unit, Unit::Part(_))));
        task.results = placed.into_iter().map(|(_, result)| result).collect();
        task.stopped_by = match task.kind {
            TaskKind::Classify => task.results.iter().find_map(|result| {
                result
                    .state
                    .skip_reason()
                    .map(|SkipReason::Gated { by }| by.clone())
            }),
            TaskKind::Judge => None,
        };
    }
}
