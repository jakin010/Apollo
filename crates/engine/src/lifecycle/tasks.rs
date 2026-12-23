//! Reading, listing, cancelling and deleting stored tasks.

use apollo_domain::subject::JudgeName;
use apollo_domain::task::Task;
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
