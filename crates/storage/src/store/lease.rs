use std::time::Duration;

use async_trait::async_trait;

use crate::dto::{Claim, ClaimQuery, Claimable, Held, Renewal};
use crate::error::Result;
use crate::{ClaimMode, Lease};

/// Who runs a task, and until when: claims, renewal and hand-back. Lease
/// times come from the database's clock.
///
/// A task whose cancel was requested (see
/// [`TaskStore::request_cancel`](super::TaskStore::request_cancel)) and that
/// is still unfinished is reported in state
/// [`TaskState::Cancelled`](apollo_domain::TaskState::Cancelled) by
/// [`claimable_tasks`](Self::claimable_tasks) and
/// [`renew_claims`](Self::renew_claims), so its runner finishes it as
/// cancelled; its stored state is unchanged.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait LeaseStore: Send + Sync {
    /// Whether other processes may share this database (SurrealDB): then
    /// leases decide who runs what. SQLite is one process's file.
    fn shared(&self) -> bool;

    /// Tasks a claim in the query's mode may take, oldest first (creation
    /// time, then id): those still `Queued` or `Processing`, including those
    /// whose cancel was requested (to finish them, as cancelled), but none of
    /// the ids the query leaves out.
    ///
    /// Except in [`ClaimMode::Force`], tasks pinned to another node whose
    /// lease ended less than the grace ago are left out, unless their cancel
    /// was requested (finishing them reads no input), and the rest are
    /// returned only when one of these holds:
    ///
    /// - it is a Classify task of a class with room;
    /// - its judge has room here;
    /// - its judge is configured here, and nobody has held it for half the
    ///   grace;
    /// - its judge isn't configured here, and nobody has held it for the
    ///   grace;
    /// - its cancel was requested;
    /// - its deadline has passed.
    async fn claimable_tasks(&self, query: &ClaimQuery) -> Result<Vec<Claimable>>;

    /// Claims the task `id` with `lease`, if it is still unfinished and `mode`
    /// and its pin allow it; its class and judge don't matter. Bumps its attempts when the
    /// claim it replaces was never handed back (its holder stopped: a crash),
    /// not when it was released or never claimed. Returns `None` when it wasn't claimable any more.
    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<Claim>>;

    /// Renews each held claim for `ttl`, whatever its task's state, and says
    /// for each (in order) whether it is still held. Doesn't count as a change
    /// to the task.
    async fn renew_claims(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewal>>;

    /// Hands held claims back (a graceful stop): the tasks are claimable at
    /// once, and the next claim counts no attempt. Returns how many were
    /// still held.
    async fn release_claims(&self, held: &[Held]) -> Result<u64>;
}
