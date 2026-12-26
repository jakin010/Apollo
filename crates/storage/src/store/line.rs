use std::time::Duration;

use async_trait::async_trait;

use crate::TaskLease;
use crate::dto::{
    Claim, EndReason, FreeEnd, Freed, Held, LineQuery, LineView, Renewed, WaitingTask,
};
use crate::error::Result;

/// The line: the tasks that wait at a place, taking them, and what a holder
/// does with its claim. A task waits exactly when it is `Queued`, and then
/// nobody holds it; a claim counts only while it is `Processing`. Every time is
/// the database's.
///
/// The position and the end time of a task never change here.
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

    /// Renews each held claim for `ttl`, and says for each, in order, what it
    /// found. A write that fails is [`Renewed::Unknown`] for its claim only.
    /// An error means that nothing is known of any claim, though some may be
    /// renewed. Doesn't count as a change to the task.
    async fn renew(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewed>>;

    /// Notes that the holder has the task and began, so that a claim that
    /// lapses counts as a crash. Returns whether `token` still holds it; again
    /// is the same. Doesn't count as a change to the task.
    ///
    /// Fails with [`StorageError::Contended`](crate::StorageError::Contended)
    /// when others kept writing the task at the same moment: nothing is noted.
    async fn start(&self, id: &str, token: &str) -> Result<bool>;

    /// Puts the task `id` back into the line, while `token` holds it. Its
    /// count of crashes in a row
    ///
    /// - starts anew when something was stored under the claim;
    /// - else grows by one when the holder had started, and its claim lapsed or
    ///   was dropped. The third isn't written: see [`FreeEnd::ThirdCrash`];
    /// - else stays.
    ///
    /// A lapse is asked again in the write, so a holder that renewed since
    /// keeps its claim.
    ///
    /// Fails with [`StorageError::Contended`](crate::StorageError::Contended)
    /// when others kept writing the task at the same moment: the claim stays.
    async fn free(&self, id: &str, token: &str, freed: &Freed) -> Result<FreeEnd>;

    /// Gives the claim `token` to the holder of `lease`, under its token. It
    /// counts as not started. Returns whether `token` still held the task.
    ///
    /// Fails with [`StorageError::Contended`](crate::StorageError::Contended)
    /// when others kept writing the task at the same moment: this call
    /// moved nothing.
    async fn move_claim(&self, id: &str, token: &str, lease: &TaskLease<'_>) -> Result<bool>;
}
