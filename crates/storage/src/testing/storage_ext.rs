use std::time::Duration;

use async_trait::async_trait;

use apollo_domain::TaskState;
use apollo_domain::task::Task;

use super::PlantedLease;
use crate::dto::{
    Claim, EndReason, Finish, Finished, NewJudge, NewTask, TaskInput, TaskSpec, WaitingTask,
};
use crate::error::Result;
use crate::store::Storage;
use crate::{Delivery, Fence};

/// The claim of a task that a test makes a held one without naming who holds it.
const PLANTED: PlantedLease<'static> = PlantedLease {
    token: "planted",
    node: "elsewhere",
    process: "planted",
    ttl: Duration::from_hours(1),
};

/// Creates, takes and finishes for tests that only need a stored, a held or a
/// finished task. All but [`plant_task`](Self::plant_task) panic on a storage
/// error, naming the task.
#[async_trait]
pub trait StorageTestExt {
    /// Creates `task` over `input`, without a pin, a passthrough or what a
    /// judge adds. It waits, or is processing under `lease`; a `task` that is
    /// processing gets a claim of its own without one.
    async fn create_plain(
        &self, task: &Task, input: impl Into<TaskSpec> + Send, lease: Option<&PlantedLease<'_>>,
    );

    /// Stores `task` for the line, to end within a day and without a head
    /// start: waiting, or processing under `lease`.
    async fn plant_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>,
        lease: Option<&PlantedLease<'_>>, pin: Option<&str>,
    ) -> Result<()>;

    /// The task `id` as a look at the line shows it; `None` when it doesn't
    /// wait.
    async fn waiting_plain(&self, id: &str) -> Option<WaitingTask>;

    /// Takes the task `id` under `lease` to run it; `None` when it doesn't
    /// wait or can't be taken.
    async fn take_plain(&self, id: &str, lease: &PlantedLease<'_>) -> Option<Claim>;

    /// Gives the claim `token` on the task `id` to another holder, under
    /// `lease`. Returns whether `token` held it.
    async fn move_plain(&self, id: &str, token: &str, lease: &PlantedLease<'_>) -> bool;

    /// Makes the task `id` a held one, if it waits: only such a task takes
    /// results and a finish.
    async fn hold_plain(&self, id: &str);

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
        &self, task: &Task, input: impl Into<TaskSpec> + Send, lease: Option<&PlantedLease<'_>>,
    ) {
        let running = task.state == TaskState::Processing;
        let lease = lease.or(running.then_some(&PLANTED));
        self.plant_task(task, &TaskInput::new(input), None, lease, None)
            .await
            .unwrap_or_else(|e| panic!("creating the task `{}`: {e}", task.id));
    }

    async fn plant_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>,
        lease: Option<&PlantedLease<'_>>, pin: Option<&str>,
    ) -> Result<()> {
        let new = NewTask {
            place: task.place.clone(),
            run_on: None,
            max_wait: Duration::from_hours(24),
            head_start: Duration::ZERO,
            pin: pin.map(str::to_string),
        };
        let holder = lease.map(PlantedLease::holder);
        let lease = lease
            .zip(holder.as_ref())
            .map(|(lease, holder)| lease.held_by(holder));
        self.store_task(task, input, judge, &new, lease.as_ref())
            .await
            .map(drop)
    }

    async fn waiting_plain(&self, id: &str) -> Option<WaitingTask> {
        let task = self
            .get_task(id)
            .await
            .unwrap_or_else(|e| panic!("reading the task `{id}`: {e}"))?;
        self.waiting_of(&task.revision, None, 10_000)
            .await
            .unwrap_or_else(|e| panic!("looking for the task `{id}`: {e}"))
            .tasks
            .into_iter()
            .find(|waiting| waiting.id == id)
    }

    async fn take_plain(&self, id: &str, lease: &PlantedLease<'_>) -> Option<Claim> {
        let waiting = self.waiting_plain(id).await?;
        self.take(&waiting, &lease.held_by(&lease.holder()), true)
            .await
            .unwrap_or_else(|e| panic!("taking the task `{id}`: {e}"))
    }

    async fn move_plain(&self, id: &str, token: &str, lease: &PlantedLease<'_>) -> bool {
        self.move_claim(id, token, &lease.held_by(&lease.holder()))
            .await
            .unwrap_or_else(|e| panic!("moving the claim of the task `{id}`: {e}"))
    }

    async fn hold_plain(&self, id: &str) {
        let Some(waiting) = self.waiting_plain(id).await else {
            return;
        };
        // Also takes one whose cancel was requested.
        let holder = PLANTED.holder();
        let lease = PLANTED.held_by(&holder);
        self.take_to_end(&waiting, &lease, EndReason::Unrunnable)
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
            self.hold_plain(id).await;
        }
        self.finish_task(id, fence, delivery, &finish)
            .await
            .unwrap_or_else(|e| panic!("finishing the task `{id}`: {e}"))
    }
}
