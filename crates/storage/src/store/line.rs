use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;

use apollo_domain::subject::JudgeName;

use crate::Lease;
use crate::dto::{
    Claim, EndReason, Found, FoundCursor, FreeEnd, Freed, Held, HeldClaim, LapsedTask, LineQuery,
    LineView, OverdueTask, Renewed, TiedTask, WaitingCount, WaitingKind, WaitingTask,
};
use crate::error::Result;

/// The line: the tasks that wait at a place, taking them, what a holder does
/// with its claim, and how much waits and is held. A task waits exactly when it
/// is `Queued`, and then nobody holds it; a claim counts only while it is
/// `Processing`. Every time is the database's.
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
    /// May another main use this database, and so take from its line? True for
    /// SurrealDB; a SQLite file has one main.
    fn several_mains(&self) -> bool;

    /// Looks at the lines of `query`, and changes nothing. The order in a line
    /// is by `queued_at`, then id. Not shown are tasks
    ///
    /// - whose cancel was requested, or whose end time has passed;
    /// - within their head start, unless the line is open;
    /// - tied to a main that isn't in `pins`;
    /// - in `skip`.
    ///
    /// A task whose row can't be read is left out and logged once. It still counts
    /// for the page, so go on with [`LineView::next`] and not by the number of
    /// tasks.
    ///
    /// For a line that starts at a bound it also tells of the tasks in front
    /// of the bound that entered the line in the last 20 seconds: new, freed
    /// or moved ones, and those whose head start ended. The same tasks are
    /// left out, but for one whose row can't be read.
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
        &self, task: &WaitingTask, lease: &Lease<'_>, started: bool,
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
        &self, task: &WaitingTask, lease: &Lease<'_>, reason: EndReason,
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
    async fn move_claim(&self, id: &str, token: &str, lease: &Lease<'_>) -> Result<bool>;

    /// The held tasks whose claim has run out, by when it did.
    ///
    /// This and the other reads of the clean-up change nothing, and what they
    /// find may have changed by the time it is written: each write asks again.
    /// They give at most `limit` tasks, those behind `after` when it is given.
    /// A page can read every task that is left to find: not every read has an
    /// index in its order, and SurrealDB sorts for each of them.
    async fn lapsed(&self, after: Option<&FoundCursor>, limit: usize) -> Result<Found<LapsedTask>>;

    /// The tasks whose end time has passed, by their end time: the waiting ones
    /// at once, a held one only [`OverdueTask::HOLDER_GRACE`] later.
    async fn overdue(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<OverdueTask>>;

    /// The waiting tasks whose cancel was requested, by their position.
    async fn cancelled_waiting(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>>;

    /// What the waiting tasks need, each once. Reads every waiting task.
    async fn waiting_kinds(&self) -> Result<Vec<WaitingKind>>;

    /// The waiting tasks of the plan `revision`, by their position. Reads every
    /// waiting task for each page.
    async fn waiting_of(
        &self, revision: &str, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>>;

    /// The waiting tasks tied to a main that isn't in `alive`, by their
    /// position. A held one isn't here: its holder is alive, or its claim runs
    /// out first.
    async fn tied_to_gone(
        &self, alive: &[String], after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<TiedTask>>;

    /// Every claim of a main, by task id, whether it has run out or not. For
    /// the start on a database that only one main uses: the process that held
    /// them is dead.
    async fn held_by_mains(&self) -> Result<Vec<HeldClaim>>;

    /// Ties every unfinished task that is tied to another main to the main
    /// `name`, and returns how many. Doesn't count as a change to the task.
    async fn retie_all(&self, name: &str) -> Result<u64>;

    /// How much waits in each line that holds a task, by place and class. In a
    /// line, Classify and judge tasks each count up to `limit` + 1, so the
    /// answer tells for each whether it is over the limit. A line whose name
    /// can't be read is left out, and logged.
    ///
    /// On SurrealDB the lines are counted one after the other: a task that
    /// changes its line meanwhile can count twice or not at all.
    async fn waiting_counts(&self, limit: u32) -> Result<Vec<WaitingCount>>;

    /// The unfinished tasks of `judge`, waiting and held ones, up to
    /// `limit` + 1.
    async fn unfinished_of(&self, judge: &JudgeName, limit: u32) -> Result<u32>;

    /// The waiting tasks of `judge`, up to `limit` + 1.
    async fn waiting_of_judge(&self, judge: &JudgeName, limit: u32) -> Result<u32>;

    /// How many tasks the helper `name` holds, over all its sessions. A claim
    /// that has run out counts until it is freed.
    async fn held_by(&self, name: &str) -> Result<u32>;

    /// The claims [`held_by`](Self::held_by) counts, by task id. One whose row
    /// can't be read is left out, and logged.
    async fn claims_of(&self, name: &str) -> Result<Vec<HeldClaim>>;

    /// How many tasks stand in front of the task `id` at the same place and in
    /// the same class, up to [`WaitingTask::LAST_POSITION`]. Which of them a
    /// machine may take plays no part. 0 for a task that doesn't wait.
    async fn position(&self, id: &str) -> Result<u32>;

    /// The upload files the unfinished tasks tied to the main `name` read, one
    /// for each such task, in no order. Other local files aren't in it.
    ///
    /// Fails when the stored input of such an upload can't be read: what isn't
    /// in the answer may be removed.
    async fn uploads_of(&self, name: &str) -> Result<Vec<PathBuf>>;

    /// [`LineStore::uploads_of`] of every unfinished task, whatever main it is
    /// tied to and also without a tie, which an update of an old database can
    /// leave. One read: a tie that moves meanwhile isn't missed.
    async fn unfinished_uploads(&self) -> Result<Vec<PathBuf>>;
}
