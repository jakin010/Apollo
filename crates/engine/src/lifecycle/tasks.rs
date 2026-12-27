//! Reading, listing, cancelling and deleting stored tasks.

use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Task, TaskState};
use apollo_storage::dto::{OwnerScope, TaskPage, TaskQuery};

use super::Engine;
use crate::dto::DeletedSubject;
use crate::error::EngineError;
use crate::submit::SubjectKey;
use crate::tasks::{TaskRead, TaskView};

impl Engine {
    /// The task `id` with its results in `view`; `None` when there is no
    /// such task.
    pub async fn get(&self, id: &str, view: TaskView) -> Result<Option<TaskRead>, EngineError> {
        self.inner.tasks.get(&self.live(), id, view).await
    }

    /// How many tasks wait before `task` for the same place and in the same
    /// class, at most 1,000. 0 for one that doesn't wait, and when the database
    /// doesn't say in time.
    pub async fn queue_position(&self, task: &Task) -> u32 {
        if task.state != TaskState::Queued {
            return 0;
        }
        let position = self.inner.store.position(&task.id);
        match tokio::time::timeout(self.database_limit(), position).await {
            Ok(Ok(position)) => position,
            Ok(Err(error)) => {
                tracing::debug!(task = %task.id, %error, "could not read a task's position");
                0
            }
            Err(_) => {
                tracing::debug!(task = %task.id, "reading a task's position timed out");
                0
            }
        }
    }

    /// A page of tasks with their results (backs `List`).
    pub async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, EngineError> {
        self.inner.tasks.list(&self.live(), query.clone()).await
    }

    /// Cancels task `id` (backs `Cancel`). One that waits has ended when this
    /// returns. A run stops at its next checkpoint and finishes the task
    /// cancelled, so right after this it may still read as running. A no-op
    /// for a finished task.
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

    /// Deletes the judge tasks about `subject_key` in `scope` (backs
    /// `DeleteSubject`), of `judge` or of every judge, configured or not, and
    /// unless `keep_sources` their sources in `scope`, also those another
    /// judge used. Repeat it after an error, and while the answer says
    /// [`more`](DeletedSubject::more). A key nothing is stored about deletes
    /// nothing.
    ///
    /// Refused without a subject secret, or while the database remembers
    /// another one.
    pub async fn delete_subject(
        &self, subject_key: &SubjectKey, judge: Option<JudgeName>, keep_sources: bool,
        scope: &OwnerScope,
    ) -> Result<DeletedSubject, EngineError> {
        self.inner
            .tasks
            .delete_subject(&self.live(), subject_key, judge, keep_sources, scope)
            .await
    }
}
