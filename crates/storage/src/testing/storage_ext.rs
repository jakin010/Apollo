use async_trait::async_trait;

use apollo_domain::TaskState;
use apollo_domain::task::{Input, Task};

use crate::dto::TaskInput;
use crate::store::Storage;
use crate::{Delivery, Fence, Lease};

/// Creates and finishes for tests that only need a stored or a finished task.
/// Both panic on a storage error, naming the task.
#[async_trait]
pub trait StorageTestExt {
    /// Creates `task` over `input`, without a pin or a passthrough.
    async fn create_plain(&self, task: &Task, input: Input, lease: Option<&Lease<'_>>);

    /// Finishes the task `id` without an error of its own. Returns whether it
    /// was written.
    async fn finish_plain(
        &self, id: &str, state: TaskState, threshold_version: Option<u64>, fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> bool;
}

#[async_trait]
impl<S: Storage + ?Sized> StorageTestExt for S {
    async fn create_plain(&self, task: &Task, input: Input, lease: Option<&Lease<'_>>) {
        self.create_task(task, &TaskInput::new(input), lease, None)
            .await
            .unwrap_or_else(|e| panic!("creating the task `{}`: {e}", task.id));
    }

    async fn finish_plain(
        &self, id: &str, state: TaskState, threshold_version: Option<u64>, fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> bool {
        self.finish_task(id, state, None, threshold_version, fence, delivery)
            .await
            .unwrap_or_else(|e| panic!("finishing the task `{id}`: {e}"))
    }
}
