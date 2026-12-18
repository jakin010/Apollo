use async_trait::async_trait;

use apollo_domain::slot::Slot;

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
    /// while its claim is `fence`, and advances the task's change marker
    /// (`changes`, and `updated_at`) once, whatever the number of slots. A
    /// slot that has finished keeps its result: the first finish wins over
    /// any later write. Returns whether it wrote: `false`, writing nothing,
    /// for a stale or cleared claim, a task that isn't stored, or an empty
    /// batch. [`Fence::Unchecked`] writes whatever the claim.
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool>;

    /// Every stored slot of the task `task_id`, in slot order, in one read;
    /// empty for a task that has none or isn't stored.
    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>>;
}
