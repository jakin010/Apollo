use surrealdb::types::SurrealValue;

use apollo_domain::slot::Slot;

use crate::dto::{StoredUpdate, Update};
use crate::error::Result;
use crate::ext::SlotExt;

/// A `results` record: one slot's result. `task_id`, `unit` and `step` are
/// its key.
#[derive(Clone, SurrealValue)]
pub(in crate::backends::surreal) struct ResultRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) unit: String,
    pub(in crate::backends::surreal) step: String,
    pub(in crate::backends::surreal) model: String,
    pub(in crate::backends::surreal) from_model: Option<String>,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) skip_reason: Option<String>,
    pub(in crate::backends::surreal) error: Option<String>,
    pub(in crate::backends::surreal) output_json: Option<String>,
    pub(in crate::backends::surreal) triggered: String,
    pub(in crate::backends::surreal) content_hash: Option<String>,
    pub(in crate::backends::surreal) low_quality: bool,
    pub(in crate::backends::surreal) mr1: Option<String>,
    pub(in crate::backends::surreal) complete: bool,
    pub(in crate::backends::surreal) basis: Option<String>,
    pub(in crate::backends::surreal) retries: i64,
}

impl ResultRow {
    /// The fields to select, in SurrealQL.
    pub(in crate::backends::surreal) const FIELDS: &str = "task_id, unit, step, model,
        from_model, state, skip_reason, error, output_json, triggered, content_hash,
        low_quality, mr1, complete, basis, retries";

    pub(in crate::backends::surreal) fn new(
        task_id: &str, slot: &Slot, update: &Update,
    ) -> Result<Self> {
        let (unit, step) = slot.columns();
        let stored = update.stored()?;
        Ok(Self {
            task_id: task_id.to_string(),
            unit,
            step,
            model: stored.model,
            from_model: stored.from_model,
            state: stored.state,
            skip_reason: stored.skip_reason,
            error: stored.error,
            output_json: stored.output_json,
            triggered: stored.triggered,
            content_hash: stored.content_hash,
            low_quality: stored.low_quality,
            mr1: stored.mr1,
            complete: stored.complete,
            basis: stored.basis,
            retries: stored.retries,
        })
    }

    /// The slot and its update.
    pub(in crate::backends::surreal) fn into_result(self) -> Result<(Slot, Update)> {
        let slot = Slot::from_columns(&self.unit, &self.step)?;
        let update = Update::try_from(StoredUpdate {
            model: self.model,
            from_model: self.from_model,
            state: self.state,
            skip_reason: self.skip_reason,
            error: self.error,
            output_json: self.output_json,
            triggered: self.triggered,
            content_hash: self.content_hash,
            low_quality: self.low_quality,
            mr1: self.mr1,
            complete: self.complete,
            basis: self.basis,
            retries: self.retries,
        })?;
        Ok((slot, update))
    }
}
