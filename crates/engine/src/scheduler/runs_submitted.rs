use std::sync::Arc;

use apollo_domain::task::Task;
use apollo_storage::dto::Freed;

use super::{Scheduler, Start};
use crate::submit::{Claim, RunsSubmitted};

impl RunsSubmitted for Scheduler {
    /// `None` while it drains or stops, while memory is over its limit, without
    /// a judge's accepted secret, while a model is full or missing, without a
    /// free slot, and when older work waits for that slot. Then the slot goes to
    /// the line.
    fn start_now(&self, task: &Task, models: &[String]) -> Option<Start> {
        // Before the check: a stop that this one didn't see waits for it.
        let storing = Arc::clone(&self.shared.storing).try_read_owned().ok()?;
        if !self.may_take_work() {
            return None;
        }
        let live = self.live();
        if let Some(name) = &task.judge
            && (live.judges.get(name).is_none() || !self.secret_accepted())
        {
            return None;
        }
        let slot = self.run_slots.reserve()?;
        let models = self.shared.models.hold(&live, models, models).ok()?;
        let counts = &self.shared.line_counts;
        if counts.older_waits(&task.place, task.class, &slot.classes()) {
            return None;
        }
        let mut start = Start::new(slot.into_slot(task.class).ok()?, models);
        start.storing = Some(storing);
        Some(start)
    }

    fn run_submitted(&self, task: &Task, claim: Claim, start: Start) {
        self.run_or_give_back(&task.id, task.class, task.judge.as_ref(), claim, start);
    }

    fn give_up(&self, task_id: &str, token: String, freed: Freed) {
        let claims = &self.shared.claims;
        claims.give_back_unanswered(task_id, token, freed);
    }

    fn task_waits(&self) {
        if let Some(line) = self.shared.line.get() {
            line.task_waits();
        }
    }
}
