use async_trait::async_trait;

use apollo_domain::slot::Slot;
use apollo_domain::value::Sample;

use crate::Fence;
use crate::error::Result;

/// Scan checkpoints per (task, unit, step), each with its `mr1`.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait SampleStore: Send + Sync {
    /// Stores classified samples of the scan in `slot` of the task `task_id`,
    /// made under the model revision `mr1`, in one transaction, while it is
    /// unfinished and its claim is `fence`. A sample replaces a stored one with
    /// the same index. It is progress of the claim, but doesn't count as a
    /// change to the task. Returns whether it wrote: `false`, writing nothing,
    /// for a stale or cleared claim, a task that has finished, was deleted or
    /// isn't stored, or an empty batch. [`Fence::Unchecked`] writes whatever
    /// the claim, also to a finished task, but not to a deleted one.
    async fn append_samples(
        &self, task_id: &str, slot: &Slot, mr1: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool>;

    /// The stored samples of the scan in `slot` of the task `task_id`,
    /// ordered by index, each with the `mr1` it was made under (`None` for a
    /// row stored without one).
    async fn load_samples(
        &self, task_id: &str, slot: &Slot,
    ) -> Result<Vec<(Sample, Option<String>)>>;
}
