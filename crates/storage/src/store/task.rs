use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::task::Task;
use async_trait::async_trait;

use crate::dto::{
    CancelAsked, DeletedTask, Finish, Finished, NewJudge, NewTask, RequestMatch, TaskInput,
    TaskPage, TaskQuery,
};
use crate::error::Result;
use crate::{Delivery, Fence, Lease, TaskLease};

/// Tasks: create, read, list, state moves, finish and delete.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait TaskStore: Send + Sync {
    /// Stores a new task and its input in one transaction, claimed by `lease`
    /// when given and pinned to `pin` (the node its input is local to) when
    /// given. The task's results are not stored here, and storage sets its
    /// timestamps. Writes nothing and fails with
    /// [`StorageError::TaskExists`](crate::StorageError::TaskExists) when a
    /// task with its id is stored, or with
    /// [`StorageError::RequestExists`](crate::StorageError::RequestExists)
    /// when its owner already has a task with its `request_id`; a create that
    /// fails leaves the `request_id` free.
    ///
    /// `judge` is given for a Judge task only. Its deadline counts from now on
    /// the database's clock; `task.deadline_at` isn't read. Its refs are
    /// stored in the same transaction: one whose source is deleted by then
    /// without its copy, and one whose source is gone (purged) with it. The
    /// sources' `updated_at` stays.
    async fn create_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, lease: Option<&Lease<'_>>,
        pin: Option<&str>,
    ) -> Result<()>;

    /// Like [`create_task`](Self::create_task), for the line
    /// ([`LineStore`](super::LineStore)): without a lease the task waits,
    /// `Queued`; with one it is `Processing` and started. Its position is
    /// now. Its state, attempts, place, pin and end time come from `lease`,
    /// `new` and `judge`; those in `task` aren't read.
    ///
    /// Returns how long after its store the task ends, on the database's
    /// clock. Counted from before the call, that is never too late.
    async fn store_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, new: &NewTask,
        lease: Option<&TaskLease<'_>>,
    ) -> Result<Duration>;

    /// The task without its results (`results` is empty).
    async fn get_task(&self, id: &str) -> Result<Option<Task>>;

    /// The task `owner` created with `request_id` (`owner` is `None` for
    /// tasks submitted without authentication), also when it is a tombstone.
    async fn task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<RequestMatch>>;

    /// A page of tasks matching `query`, without their results, newest first
    /// (by creation time, then id). Deleted tasks (tombstones) are listed only
    /// when `query.states` names [`TaskState::Deleted`].
    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage>;

    /// Number of tasks in each state; states with no tasks are left out.
    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>>;

    /// Moves a task that is still `Queued` or `Processing` to `state`, which
    /// must be one of those two, while it is claimed as `fence` says. A
    /// finished task keeps its state. Returns whether the state was written;
    /// a terminal `state` is refused with
    /// [`StorageError::Invalid`](crate::StorageError::Invalid).
    async fn set_task_state(&self, id: &str, state: TaskState, fence: Fence<'_>) -> Result<bool>;

    /// Marks a cancel requested on a task that is still `Queued` or
    /// `Processing`, in one conditional write, so a task that has just
    /// finished is never touched. Says who has to end it now. Asking again is
    /// no error and gives the answer of that moment. A waiting task that can't
    /// be read is an error, its cancel stored all the same.
    async fn request_cancel(&self, id: &str) -> Result<CancelAsked>;

    /// Finishes a task that is still `Queued` or `Processing`, while it is
    /// claimed as `fence` says and the conditions of `finish` hold: sets its
    /// state, error, threshold version and `finished_at`, stores its
    /// judgement, counts one change for its watchers, and writes its one
    /// FINISHED outbox row as `delivery` says, all in one transaction. With
    /// [`Delivery::Off`] the row is stored as delivered, so nothing is
    /// pending. The first finish wins: a task that has finished keeps its
    /// state, judgement and row, so a later finish (a stale runner, another
    /// instance, a cancel) writes nothing. Anything but
    /// [`Finished::Written`] wrote nothing. A state a task doesn't finish in
    /// is refused with [`StorageError::Invalid`](crate::StorageError::Invalid).
    /// The claim stays until its holder hands it back.
    async fn finish_task(
        &self, id: &str, fence: Fence<'_>, delivery: Delivery<'_>, finish: &Finish,
    ) -> Result<Finished>;

    /// Deletes a task: removes its input, results, samples, outbox row,
    /// judgement and refs, and the cache entries (content entries and URL
    /// hints) of its results' content hashes, of the texts its results hold
    /// (the whole text and each part read from a video's frames) and of its
    /// subject's texts. A stored subject that can't be read is logged and
    /// doesn't stop the delete.
    ///
    /// Every judge the task is a source of loses its copy of it, so a judge
    /// still running can't finish with that copy
    /// ([`Finished::CopyGone`]). Those judges change in nothing else: one that
    /// has finished keeps its judgement and `updated_at`.
    ///
    /// The task row stays as a tombstone: state [`TaskState::Deleted`],
    /// keeping its id, kind, owner, request id, class, revision, profile,
    /// attempts and `created_at`, and of a Judge task also its judge, its
    /// subject key hash, its secret id and its request hash, which are keyed.
    /// Its metadata, error, `threshold_version`, claim, pin, deadline and
    /// `finished_at` are cleared, and so is a Classify's request hash;
    /// `updated_at` is now (when it was deleted, which retention goes by).
    /// With its claim cleared, no runner's fenced write lands any more. `None`
    /// when there is no such task. Idempotent: the row of a tombstone is left
    /// as it is, and data still stored for it is removed (`deleted_now: false`
    /// when there was none).
    ///
    /// SQLite does it in one transaction. SurrealDB makes the tombstone
    /// first, in a small write that a run's frequent writes can't keep
    /// refusing, then removes the data in a second transaction. When the
    /// second fails (with [`StorageError::Contended`](crate::StorageError::Contended)
    /// when it kept conflicting), the task is a tombstone with data left:
    /// deleting it again removes the rest.
    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>>;

    /// Removes finished tasks, and tombstones of deleted ones, last updated
    /// before `cutoff_unix_secs`, with their input, results, samples,
    /// outbox row, judgement and refs. Cache entries, plan revisions and the
    /// copies judges have of a removed task stay. Returns the number
    /// of tasks removed.
    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64>;
}
