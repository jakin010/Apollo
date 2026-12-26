use async_trait::async_trait;

use crate::TaskLease;
use crate::dto::{Claim, EndReason, LineQuery, LineView, WaitingTask};
use crate::error::Result;

/// The line: the tasks that wait at a place, and taking them. A task waits
/// exactly when it is `Queued`, and then nobody holds it. Every time is the
/// database's.
///
/// It knows only tasks with a position and an end time, as
/// [`TaskStore::store_task`](super::TaskStore::store_task) stores them.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait LineStore: Send + Sync {
    /// Looks at the lines of `query`, and changes nothing. The order in a line
    /// is by `queued_at`, then id. Not shown are tasks
    ///
    /// - whose cancel was requested, or whose end time has passed;
    /// - within their head start, unless the line is open;
    /// - tied to a main that isn't in `pins`;
    /// - in `skip`.
    ///
    /// For a line that starts at a bound it also tells of the tasks in front
    /// of the bound that entered the line in the last 20 seconds: new, freed
    /// or moved ones, and those whose head start ended. The same tasks are
    /// left out.
    async fn waiting(&self, query: &LineQuery) -> Result<LineView>;

    /// Those of `tasks`, each an id with the `changes` a look showed, that
    /// still wait and haven't changed since.
    async fn still_waiting(&self, tasks: &[(String, i64)]) -> Result<Vec<(String, i64)>>;

    /// Takes a waiting task to run it: it becomes `Processing`, held by
    /// `lease`. `started` says that the holder begins at once, so that a claim
    /// that lapses counts as a crash. `None`, and nothing written, when the
    /// task changed since the look, its cancel was requested, its end time has
    /// passed, or others kept writing it at the same moment.
    async fn take(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
    ) -> Result<Option<Claim>>;

    /// Takes a waiting task only to finish it. It counts as not started, so a
    /// main that dies before the finish counts no crash. For
    /// [`EndReason::Cancelled`] and [`EndReason::Overdue`] its cancel must be
    /// requested or its end time have passed, whatever changed since the look;
    /// for [`EndReason::Unrunnable`] it may also be unchanged since. `None`
    /// when that doesn't hold, or when the task doesn't wait any more.
    ///
    /// Fails with [`StorageError::Contended`](crate::StorageError::Contended)
    /// when others kept writing the task at the same moment: it may still
    /// wait.
    async fn take_to_end(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>>;
}
