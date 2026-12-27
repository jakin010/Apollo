use async_trait::async_trait;

use apollo_domain::slot::{Slot, Unit};

use crate::Fence;
use crate::dto::Update;
use crate::error::Result;

/// Step results per (task, unit, step), written in fenced batches.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait ResultStore: Send + Sync {
    /// Writes each slot's update to the task `task_id` in one transaction,
    /// while it is unfinished and its claim is `fence`, and advances the task's
    /// change marker (`changes`, and `updated_at`) once, whatever the number of
    /// slots. A slot that has finished keeps its result: the first finish wins
    /// over any later write. Returns whether it wrote: `false`, writing
    /// nothing, for a stale or cleared claim, a task that has finished, was
    /// deleted or isn't stored, or an empty batch. [`Fence::Unchecked`] writes
    /// whatever the claim, also to a finished task, but not to a deleted one.
    ///
    /// A slot that is done, failed or skipped now and hadn't finished before is
    /// progress of the claim: see [`LineStore::free`](super::LineStore::free).
    /// Each result stored under a claim keeps which machine held it.
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool>;

    /// Removes every result of the task's `units`, finished ones too, so that
    /// [`ResultStore::write_batch`] can store them again. One transaction,
    /// fenced and marked as `write_batch` is, but never progress: `false`,
    /// removing nothing, for a stale or cleared claim, a task that has
    /// finished, was deleted or isn't stored, or an empty list; `true`
    /// otherwise, also when the units had no results. Samples and cache entries
    /// stay.
    async fn clear_results(&self, task_id: &str, fence: Fence<'_>, units: &[Unit]) -> Result<bool>;

    /// Every stored slot of the task `task_id`, in slot order, in one read;
    /// empty for a task that has none or isn't stored.
    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>>;
}
