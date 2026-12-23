use apollo_domain::plan::Step;
use apollo_domain::slot::Unit;
use apollo_domain::task::{RunProfile, StepResult, StepState};
use apollo_domain::value::Value;
use apollo_storage::dto::Update;

use super::ModelConfigExt;
use crate::live::Live;

pub(crate) trait StepResultExt {
    /// A queued result of `step` over `unit`.
    fn queued_for(unit: Unit, step: &Step) -> Self;

    /// The result of `step` over `unit` that the store holds as `update`.
    fn from_stored(unit: Unit, step: &Step, update: Update) -> Self;

    /// Sets the result done with `value`: what fired and the model revision
    /// as `live` has them, the hash of what the step read, and the basis of
    /// the task's `profile`.
    fn set_done(
        &mut self, value: Value, content_hash: Option<String>, complete: bool, live: &Live,
        profile: RunProfile,
    );
}

impl StepResultExt for StepResult {
    fn queued_for(unit: Unit, step: &Step) -> Self {
        Self::queued(
            unit,
            step.name.clone(),
            step.model.clone(),
            step.from.clone(),
        )
    }

    fn from_stored(unit: Unit, step: &Step, update: Update) -> Self {
        let segments = match &update.value {
            Some(Value::Scan(scan)) => scan.segments.clone(),
            _ => Vec::new(),
        };
        Self {
            unit,
            step: step.name.clone(),
            model: update.model,
            from: step.from.clone(),
            state: update.state,
            value: update.value,
            triggered: update.triggered,
            segments,
            mr1: update.mr1,
            error: update.error,
            low_quality: update.low_quality,
            content_hash: update.content_hash,
            complete: update.complete,
            basis: update.basis,
            retries: update.retries,
        }
    }

    fn set_done(
        &mut self, value: Value, content_hash: Option<String>, complete: bool, live: &Live,
        profile: RunProfile,
    ) {
        let label = self.model.as_str();
        if let Some(model) = live.config.models.get(label) {
            (self.triggered, self.low_quality) = model.report(&value);
        }
        self.mr1 = live.workers.mr1(label).as_deref().map(str::to_string);
        self.state = StepState::Done;
        self.value = Some(value);
        self.content_hash = content_hash;
        self.complete = complete;
        self.basis = profile.basis();
    }
}
