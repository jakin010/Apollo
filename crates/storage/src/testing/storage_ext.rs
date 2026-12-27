use std::time::Duration;

use async_trait::async_trait;

use apollo_domain::TaskState;
use apollo_domain::task::Task;

use crate::dto::{Finish, Finished, NewTask, TaskInput, TaskSpec};
use crate::store::Storage;
use crate::{ClaimMode, Delivery, Fence, Holder, Lease, TaskLease};

/// The claim of a task that a test makes a held one without naming who holds it.
const PLANTED: Lease<'static> = Lease {
    token: "planted",
    node: "elsewhere",
    process: "planted",
    ttl: Duration::from_hours(1),
};

/// Creates and finishes for tests that only need a stored or a finished task.
/// Both panic on a storage error, naming the task.
#[async_trait]
pub trait StorageTestExt {
    /// Creates `task` over `input`, without a pin, a passthrough or what a
    /// judge adds. A queued one enters the line, to end within a day, or is
    /// held and processing under `lease`; another stays as it is, a processing
    /// one under a claim of its own without a `lease`.
    async fn create_plain(
        &self, task: &Task, input: impl Into<TaskSpec> + Send, lease: Option<&Lease<'_>>,
    );

    /// Makes the task `id` a held one, which its creation left as it was: only
    /// such a task takes results and a finish. With [`Fence::Unchecked`] one that
    /// nobody holds gets a claim first.
    async fn hold_plain(&self, id: &str, fence: Fence<'_>);

    /// Finishes the task `id` without an error of its own, a judgement or a
    /// condition. With [`Fence::Unchecked`] a waiting task is made a held one
    /// first.
    async fn finish_plain(
        &self, id: &str, state: TaskState, threshold_version: Option<u64>, fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Finished;
}

#[async_trait]
impl<S: Storage + ?Sized> StorageTestExt for S {
    async fn create_plain(
        &self, task: &Task, input: impl Into<TaskSpec> + Send, lease: Option<&Lease<'_>>,
    ) {
        let input = TaskInput::new(input);
        let created = if task.state == TaskState::Queued {
            let new = NewTask {
                place: task.place.clone(),
                run_on: None,
                max_wait: Duration::from_hours(24),
                head_start: Duration::ZERO,
                pin: None,
            };
            let holder = lease.map(|lease| Holder::Main {
                name: lease.node.into(),
                process: lease.process.into(),
            });
            let lease = lease.zip(holder.as_ref()).map(|(lease, holder)| TaskLease {
                token: lease.token,
                holder,
                ttl: lease.ttl,
            });
            let stored = self.store_task(task, &input, None, &new, lease.as_ref());
            stored.await.map(drop)
        } else {
            let running = task.state == TaskState::Processing;
            let lease = lease.or(running.then_some(&PLANTED));
            self.create_task(task, &input, None, lease, None).await
        };
        created.unwrap_or_else(|e| panic!("creating the task `{}`: {e}", task.id));
    }

    async fn hold_plain(&self, id: &str, fence: Fence<'_>) {
        if fence.token().is_none() {
            self.claim_task(id, &PLANTED, ClaimMode::Open, Duration::ZERO)
                .await
                .unwrap_or_else(|e| panic!("claiming the task `{id}`: {e}"));
        }
        self.set_task_state(id, TaskState::Processing, fence)
            .await
            .unwrap_or_else(|e| panic!("holding the task `{id}`: {e}"));
    }

    async fn finish_plain(
        &self, id: &str, state: TaskState, threshold_version: Option<u64>, fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Finished {
        let finish = Finish {
            threshold_version,
            ..Finish::new(state)
        };
        if fence.token().is_none() {
            self.hold_plain(id, fence).await;
        }
        self.finish_task(id, fence, delivery, &finish)
            .await
            .unwrap_or_else(|e| panic!("finishing the task `{id}`: {e}"))
    }
}
