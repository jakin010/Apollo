//! Reading, listing, cancelling and deleting stored tasks.

use apollo_domain::task::Task;
use apollo_storage::dto::{TaskPage, TaskQuery};

use super::Engine;
use crate::error::EngineError;
use crate::tasks::{TaskRead, TaskView};

impl Engine {
    /// The task `id` with its results in `view`; `None` when there is no
    /// such task.
    #[cfg_attr(not(test), expect(dead_code, reason = "the Tasks service calls it"))]
    pub(crate) async fn get(
        &self, id: &str, view: TaskView,
    ) -> Result<Option<TaskRead>, EngineError> {
        self.inner.tasks.get(&self.live(), id, view).await
    }

    /// A page of tasks with their results (backs `List`).
    pub async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, EngineError> {
        self.inner.tasks.list(&self.live(), query.clone()).await
    }

    /// Requests the cancel of task `id` (backs `Cancel`): its run stops at
    /// the next checkpoint and finishes it cancelled. A no-op for a finished
    /// task. Right after it the task may still read as running.
    pub async fn cancel(&self, id: &str) -> Result<(), EngineError> {
        self.inner.tasks.cancel(&self.live(), id).await
    }

    /// Deletes task `id`'s data (backs `Delete`), leaving a tombstone that
    /// keeps its id, owner and request id until retention; a run of it here
    /// stops at once and writes nothing more. Returns the tombstone.
    /// Idempotent.
    pub async fn delete_task(&self, id: &str) -> Result<Task, EngineError> {
        self.inner.tasks.delete(&self.live(), id).await
    }
}
