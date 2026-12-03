//! Task leases on the engine's side: which tasks this process runs (and keeps
//! renewing), taking over tasks of instances that stopped, and handing tasks
//! back on a graceful stop. The storage side is `apollo_storage::lease`.
//!
//! Every run holds a claim: a token written with the task (by the instance
//! that created it, or took it over). Its writes only apply while the claim is
//! still its token, and it renews the claim every third of the lease. With a
//! shared database another instance takes a task over once its lease has
//! lapsed; the old runner, if it still runs, is then fenced out, and stops when
//! its renewal says so. A run that can't get a renewal confirmed for 5/6 of the
//! lease (the database is out of reach) stops before its lease can lapse, and
//! hands its task back once the database answers, so no attempt is counted.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use apollo_domain::{ErrorKind, Input, Task, TaskError, TaskState};
use apollo_storage::{ClaimMode, Claimable, Fence, Held, Lease, Renewal, StorageError, TaskCursor};

use crate::error::{EngineError, Overload};
use crate::{Engine, Inner, Phase, Reservation, Run, aggregate};

/// Resume attempts before a task is declared poison and failed.
pub(crate) const MAX_RESUME_ATTEMPTS: u32 = 3;

/// How many lease periods another node's pinned task waits before it is
/// failed (its node may come back for it meanwhile).
const PIN_GRACE_LEASES: u32 = 10;

/// Candidates read per page of a takeover pass.
pub(crate) const PAGE: usize = 64;

/// Pages a takeover pass reads at most (a forced one reads them all, and so
/// does one for this node's pinned tasks).
pub(crate) const PASS_PAGES: usize = 4;

/// How long a task this instance can't run is left out of takeover passes, in
/// lease periods.
const UNRUNNABLE_LEASES: u32 = 10;

/// One run of a task by this process.
pub(crate) struct RunCtl {
    pub(crate) task_id: String,
    /// The claim: fences the run's writes.
    pub(crate) token: String,
    /// Stops the run's items at their next checkpoint (a cancel).
    pub(crate) cancel: Arc<AtomicBool>,
    /// The claim is gone (taken over, or handed back on a stop), or no renewal
    /// was confirmed in time: the run writes nothing more.
    lost: AtomicBool,
    /// When the last renewal known to have held this claim (or the claim's own
    /// write) was sent: on the database's clock the lease lasts at least
    /// `lease_ttl` from then.
    confirmed: std::sync::Mutex<Instant>,
}

impl RunCtl {
    pub(crate) fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub(crate) fn confirmed(&self) -> Instant {
        *self
            .confirmed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A renewal sent at `sent` held the claim.
    pub(crate) fn confirm(&self, sent: Instant) {
        let mut confirmed = self
            .confirmed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *confirmed = (*confirmed).max(sent);
    }

    fn held(&self) -> Held {
        Held {
            task_id: self.task_id.clone(),
            token: self.token.clone(),
        }
    }
}

/// A run's registration; dropping it (however the run ends) unregisters it.
pub(crate) struct Running {
    inner: Arc<Inner>,
    pub(crate) ctl: Arc<RunCtl>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut runs = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if runs
            .get(&self.ctl.task_id)
            .is_some_and(|c| Arc::ptr_eq(c, &self.ctl))
        {
            runs.remove(&self.ctl.task_id);
        }
    }
}

/// What a takeover pass remembers between passes.
#[derive(Default)]
pub(crate) struct Takeover {
    /// Tasks this instance can't run (a model or pipeline it lacks), and when
    /// that was found.
    unrunnable: HashMap<String, Instant>,
}

/// Which tasks a takeover pass may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Any this instance may run.
    All,
    /// Only those whose input is local to this node, while it is drained by
    /// hand: nobody else can run them, and they were admitted here already.
    Pinned,
}

/// What became of one candidate.
enum Taken {
    Yes,
    No,
    /// No room for more work: end the pass.
    Full,
}

impl Engine {
    /// The lease for a claim with `token`.
    pub(crate) fn lease<'a>(&'a self, token: &'a str) -> Lease<'a> {
        Lease {
            token,
            node: &self.inner.node,
            process: &self.inner.process,
            ttl: self.inner.lease_ttl,
        }
    }

    /// This instance's node id.
    pub fn node(&self) -> &str {
        &self.inner.node
    }

    /// The fence for this handle's writes: its run's claim, if it is a run's.
    pub(crate) fn fence(&self) -> Fence<'_> {
        match &self.run {
            Some(run) => Fence::Claim(&run.token),
            None => Fence::Unchecked,
        }
    }

    /// Whether this handle's run has lost its claim (it writes nothing more).
    pub(crate) fn lost(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.lost())
    }

    /// Register a run of `task_id` with claim `token`, whose write was sent at
    /// `claimed_at`. `None` once the engine is shutting down.
    pub(crate) fn register(
        &self, task_id: &str, token: String, claimed_at: Instant,
    ) -> Option<Running> {
        let ctl = Arc::new(RunCtl {
            task_id: task_id.to_string(),
            token,
            cancel: Arc::new(AtomicBool::new(false)),
            lost: AtomicBool::new(false),
            confirmed: std::sync::Mutex::new(claimed_at),
        });
        let old = {
            // Checked under the lock the shutdown's snapshot takes: a run is
            // either in that snapshot, or refused.
            let mut runs = self
                .inner
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.closing.load(Ordering::SeqCst) {
                return None;
            }
            runs.insert(task_id.to_string(), ctl.clone())
        };
        // Its deadline may be the earliest (a slow claim write).
        self.inner.registered.notify_one();
        // Claims leave out tasks this process runs, so there's no earlier run;
        // if there were, it would be fenced out anyway: stop it.
        if let Some(old) = old {
            self.lose(&old);
        }
        Some(Running {
            inner: Arc::clone(&self.inner),
            ctl,
        })
    }

    /// The handle a run's work goes through: pinned to the current config,
    /// and fenced by the run's claim.
    pub(crate) fn running(&self, run: &Running) -> Engine {
        let mut handle = self.pinned();
        handle.run = Some(Arc::clone(&run.ctl));
        handle
    }

    /// The run lost its claim: it writes nothing more, and its items stop at
    /// their next checkpoint.
    fn lose(&self, ctl: &RunCtl) {
        ctl.lost.store(true, Ordering::SeqCst);
        ctl.cancel.store(true, Ordering::SeqCst);
        self.inner.cancelled.notify_waiters();
    }

    /// Stop this process's run of `task_id`, if there is one, as a run whose
    /// claim is gone (its task was deleted): its items stop at their next
    /// checkpoint, and it writes nothing more.
    pub(crate) fn stop_run(&self, task_id: &str) {
        let run = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(task_id)
            .cloned();
        if let Some(run) = run
            && !run.lost()
        {
            self.lose(&run);
        }
    }

    fn runs(&self) -> Vec<Arc<RunCtl>> {
        self.inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// The claim `run` holds, renewed now: whether it still holds it, and the
    /// task's state. On a shared database it waits a renewal period at most.
    pub(crate) async fn renew_one(&self, run: &RunCtl) -> Renewal {
        let held = [run.held()];
        let sent = Instant::now();
        let renewal = self.inner.storage.renew_claims(&held, self.inner.lease_ttl);
        let renewed = if self.inner.storage.shared() {
            match tokio::time::timeout(self.renew_every(), renewal).await {
                Ok(r) => r,
                Err(_) => return Renewal::Unknown,
            }
        } else {
            renewal.await
        };
        let renewal = match renewed {
            Ok(r) => r.first().copied().unwrap_or(Renewal::Unknown),
            Err(_) => Renewal::Unknown,
        };
        if let Renewal::Held(_) = renewal {
            run.confirm(sent);
        }
        renewal
    }

    /// How often claims are renewed, and how long one renewal may take at most.
    pub(crate) fn renew_every(&self) -> Duration {
        self.inner.lease_ttl / 3
    }

    /// How long a run goes on without a confirmed renewal: 5/6 of the lease.
    /// The last sixth is margin for the database's clock (a step, or skew
    /// between clustered SurrealDB nodes).
    pub(crate) fn unconfirmed_limit(&self) -> Duration {
        self.inner.lease_ttl * 5 / 6
    }

    /// How long until the earliest deadline of a run still going (see
    /// [`Engine::unconfirmed_limit`]); a renewal period when none is.
    pub(crate) fn next_deadline(&self) -> Duration {
        self.runs()
            .iter()
            .filter(|r| !r.lost())
            .map(|r| {
                self.unconfirmed_limit()
                    .saturating_sub(r.confirmed().elapsed())
            })
            .min()
            .unwrap_or_else(|| self.renew_every())
    }

    /// Start watching the runs' deadlines (with a shared database): each run
    /// is stopped once no renewal has been confirmed for
    /// [`Engine::unconfirmed_limit`], however long a renewal takes.
    pub(crate) fn spawn_deadlines(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                let wait = engine.next_deadline().max(Duration::from_millis(1));
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    // A new run, whose deadline may come first.
                    _ = engine.inner.registered.notified() => {}
                }
                engine.stop_unconfirmed(&engine.runs());
            }
        });
    }

    /// Start renewing this process's claims (its tasks' and its webhook
    /// deliveries') every third of the lease (with a shared database; on
    /// SQLite nobody takes a claim over). It goes on while the engine stops,
    /// until its claims are handed back.
    pub(crate) fn spawn_renewal(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(engine.renew_every());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                tokio::join!(engine.renew_runs(), engine.renew_deliveries());
            }
        });
    }

    /// Renew the claims of the runs still going, and hand back those of runs
    /// stopped because no renewal was confirmed in time.
    async fn renew_runs(&self) {
        let live: Vec<Arc<RunCtl>> = self.runs().into_iter().filter(|r| !r.lost()).collect();
        let pending = self
            .inner
            .unreleased
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        tokio::join!(self.renew_live(&live), self.release_unreleased(pending));
    }

    /// Renew `runs`' claims, waiting a renewal period at most, and act on what
    /// the renewal found. (Runs whose renewals aren't confirmed in time are
    /// stopped by [`Engine::spawn_deadlines`].)
    async fn renew_live(&self, runs: &[Arc<RunCtl>]) {
        // No round trip, so nothing to tell about the connection.
        if runs.is_empty() {
            return;
        }
        let held: Vec<Held> = runs.iter().map(|r| r.held()).collect();
        let sent = Instant::now();
        let limit = self.renew_every();
        let renewal = self.inner.storage.renew_claims(&held, self.inner.lease_ttl);
        match tokio::time::timeout(limit, renewal).await {
            Ok(Ok(renewals)) => {
                self.connected(true);
                for (run, renewal) in runs.iter().zip(renewals) {
                    match renewal {
                        Renewal::Held(state) => {
                            run.confirm(sent);
                            // Finished or cancelled elsewhere (a cancel through
                            // another instance, say): the items stop and finish
                            // as cancelled.
                            if aggregate::task_terminal(state)
                                && !run.cancel.swap(true, Ordering::SeqCst)
                            {
                                tracing::info!(task = %run.task_id, state = state.as_str(), "task finished elsewhere; stopping it");
                                self.inner.cancelled.notify_waiters();
                            }
                        }
                        Renewal::Unknown => {}
                        Renewal::Lost => {
                            if !run.lost() {
                                tracing::warn!(task = %run.task_id, "lost the task's lease (another instance took it over); stopping it");
                                self.lose(run);
                            }
                        }
                    }
                }
            }
            // Out of touch with the database: the runs go on until their
            // deadline, and the next tick tries again.
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not renew task leases");
                self.connected(false);
            }
            Err(_) => {
                tracing::warn!(after = ?limit, "renewing task leases timed out");
                self.connected(false);
            }
        }
    }

    /// Hand `run`'s claim back with the stopped runs' (by the renewal loop,
    /// fenced by token), as it ends without finishing.
    pub(crate) fn unrelease_later(&self, run: &RunCtl) {
        self.lose(run);
        self.inner
            .unreleased
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(run.held());
    }

    /// Stop the runs with no renewal confirmed for most of the lease: past
    /// this, their lease may lapse on the database's clock and another
    /// instance take the task over. Their claims are handed back later.
    fn stop_unconfirmed(&self, runs: &[Arc<RunCtl>]) {
        for run in runs {
            let unconfirmed = run.confirmed().elapsed();
            if run.lost() || unconfirmed < self.unconfirmed_limit() {
                continue;
            }
            tracing::warn!(task = %run.task_id, ?unconfirmed, "no lease renewal confirmed for most of the lease; stopping the task, to hand it back once the database answers");
            self.lose(run);
            self.inner
                .unreleased
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(run.held());
        }
    }

    /// Hand back `held`, claims of stopped runs, waiting a renewal period at
    /// most; kept for the next tick unless the database answers. Fenced by
    /// token, so a claim taken over meanwhile is left alone.
    async fn release_unreleased(&self, held: Vec<Held>) {
        if held.is_empty() {
            return;
        }
        let limit = self.renew_every();
        match tokio::time::timeout(limit, self.inner.storage.release_claims(&held)).await {
            Ok(Ok(n)) => {
                self.connected(true);
                self.inner
                    .unreleased
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|h| !held.contains(h));
                tracing::info!(
                    tasks = n,
                    "handed back tasks whose lease could not be renewed"
                );
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not hand back stopped tasks; trying again");
                self.connected(false);
            }
            Err(_) => {
                tracing::warn!(after = ?limit, "handing back stopped tasks timed out; trying again");
                self.connected(false);
            }
        }
    }

    /// Note whether the database answered, for [`Engine::settled`] and the
    /// database contact the load sampler reports.
    pub(crate) fn connected(&self, ok: bool) {
        if ok {
            let at = self.inner.epoch.elapsed().as_millis() as u64;
            self.inner.last_ok.fetch_max(at, Ordering::Relaxed);
        }
        let mut since = self
            .inner
            .connected_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match (ok, *since) {
            (true, None) => *since = Some(Instant::now()),
            (false, _) => *since = None,
            _ => {}
        }
    }

    /// When the database last answered (when the engine was built, until it
    /// does).
    pub(crate) fn last_ok(&self) -> Instant {
        let ms = self.inner.last_ok.load(Ordering::Relaxed);
        self.inner.epoch + Duration::from_millis(ms)
    }

    /// Whether this instance has been in touch with the database for a whole
    /// lease, so a lease that lapsed meanwhile really lapsed (not just while
    /// the database was out of reach for everyone).
    pub(crate) fn settled(&self) -> bool {
        self.inner
            .connected_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|t| t.elapsed() >= self.inner.lease_ttl)
    }

    /// How long another node's pinned task waits before it is failed.
    fn pin_grace(&self) -> Duration {
        self.inner.lease_ttl * PIN_GRACE_LEASES
    }

    /// Start the takeover loop: every third of the lease, take over tasks
    /// whose instance stopped (shared database only).
    pub(crate) fn spawn_takeover(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(engine.inner.lease_ttl / 3);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                if engine.inner.closing.load(Ordering::SeqCst) {
                    return;
                }
                let lifecycle = &engine.inner.lifecycle;
                let scope = if lifecycle.taking_work() {
                    Scope::All
                } else if lifecycle.phase() < Phase::Draining {
                    // Drained by hand, maybe for long: only this node's own
                    // uploads and local files (handed back after a database
                    // hiccup, say), which nobody else can run.
                    Scope::Pinned
                } else {
                    // Draining or stopping: take nothing, but keep reading,
                    // so the contact it reports stays current.
                    engine.keep_in_touch().await;
                    continue;
                };
                if let Err(e) = engine.take_over(scope, Some(engine.inner.lease_ttl)).await {
                    tracing::warn!(error = %e, "could not look for tasks to take over");
                }
            }
        });
    }

    /// Read the database as a takeover pass would, waiting a lease at most,
    /// and claim nothing: only to note whether it answers.
    async fn keep_in_touch(&self) {
        let read = self.inner.storage.claimable_tasks(
            ClaimMode::Open,
            &self.inner.node,
            &[],
            self.pin_grace(),
            None,
            1,
        );
        let ok = matches!(
            tokio::time::timeout(self.inner.lease_ttl, read).await,
            Ok(Ok(_))
        );
        self.connected(ok);
    }

    /// Whether a takeover pass of `scope` may take work now: not shutting
    /// down, and taking work over (for this node's pinned tasks, not draining
    /// for a stop).
    fn taking(&self, scope: Scope) -> bool {
        let lifecycle = &self.inner.lifecycle;
        !self.inner.closing.load(Ordering::SeqCst)
            && match scope {
                Scope::All => lifecycle.taking_work(),
                Scope::Pinned => lifecycle.phase() < Phase::Draining,
            }
    }

    /// Returns once a pass of `scope` may take no more work (at once if so).
    async fn until_not_taking(&self, scope: Scope) {
        let lifecycle = &self.inner.lifecycle;
        let stop = async {
            match scope {
                Scope::All => lifecycle.until_not_taking_work().await,
                Scope::Pinned => lifecycle.reached(Phase::Draining).await,
            }
        };
        tokio::select! {
            () = stop => {}
            () = self.until_closing() => {}
        }
    }

    /// Returns once the engine is shutting down (at once if it is).
    async fn until_closing(&self) {
        let closed = self.inner.closed.notified();
        tokio::pin!(closed);
        // Registered before the check, so a wake in between isn't missed.
        closed.as_mut().enable();
        if self.inner.closing.load(Ordering::SeqCst) {
            return;
        }
        closed.await;
    }

    /// One takeover pass: claim and start the tasks this instance may take
    /// (of `scope`), up to its free room. On a database only this process
    /// uses (SQLite), at startup, that is every unfinished task, as before
    /// leases existed. Returns how many were taken.
    ///
    /// On a shared database each read of candidates waits `limit` at most
    /// (`None`: as long as it takes); one that times out leaves this instance
    /// unsettled, as one that fails does.
    ///
    /// A drain (or `apollo drain`, or the hand-back) ends the pass at once,
    /// so a stop's hand-back needn't wait for it: reads are dropped, and a
    /// candidate not claimed yet is left. A claim already sent finishes, and
    /// its task is started or handed back.
    pub(crate) async fn take_over(
        &self, scope: Scope, limit: Option<Duration>,
    ) -> Result<usize, EngineError> {
        let mut memo = self.inner.takeover.lock().await;
        if !self.taking(scope) {
            return Ok(0);
        }
        let storage = &self.inner.storage;
        let force = !storage.shared();
        let mode = if force {
            ClaimMode::Force
        } else if self.settled() {
            ClaimMode::Expired
        } else {
            ClaimMode::Open
        };
        let forget_after = self.inner.lease_ttl * UNRUNNABLE_LEASES;
        memo.unrunnable.retain(|_, at| at.elapsed() < forget_after);
        let mut taken = 0;
        let mut after: Option<TaskCursor> = None;
        let mut looked_again = false;
        // A pinned pass skips what it won't take, so it reads to the end: its
        // own tasks may sit behind more than a pass's pages of others'.
        let all_pages = force || scope == Scope::Pinned;
        for page_no in 0.. {
            if (!all_pages && page_no == PASS_PAGES) || !self.taking(scope) {
                break;
            }
            let mut skip: Vec<String> = memo.unrunnable.keys().cloned().collect();
            skip.extend(self.runs().iter().map(|r| r.task_id.clone()));
            let read = storage.claimable_tasks(
                mode,
                &self.inner.node,
                &skip,
                self.pin_grace(),
                after.as_ref(),
                PAGE,
            );
            let sent = Instant::now();
            let limited = async {
                match limit.filter(|_| !force) {
                    None => Ok(read.await),
                    Some(limit) => tokio::time::timeout(limit, read).await.map_err(|_| limit),
                }
            };
            // Only a read, so a drain may drop it.
            let read = tokio::select! {
                read = limited => match read {
                    Ok(read) => read,
                    Err(limit) => {
                        self.connected(false);
                        return Err(StorageError::Timeout(limit).into());
                    }
                },
                () = self.until_not_taking(scope) => return Ok(taken),
            };
            let page = match read {
                Ok(page) => {
                    self.connected(true);
                    // A read that took this long may have waited out an
                    // outage, and a lease it found lapsed may have lapsed for
                    // want of the database: its holder hands it back once the
                    // database answers. Look again once such hand-backs have
                    // landed (half a lease; holders retry every third), and
                    // take what has lapsed then.
                    if mode == ClaimMode::Expired
                        && !looked_again
                        && sent.elapsed() > self.renew_every()
                    {
                        tracing::warn!(took = ?sent.elapsed(), "looking for tasks to take over was slow; looking again in half a lease");
                        looked_again = true;
                        tokio::select! {
                            () = tokio::time::sleep(self.inner.lease_ttl / 2) => continue,
                            () = self.until_not_taking(scope) => return Ok(taken),
                        }
                    }
                    page
                }
                Err(e) => {
                    self.connected(false);
                    return Err(e.into());
                }
            };
            let Some(last) = page.last() else { break };
            after = Some(TaskCursor {
                created_at: last.created_at,
                id: last.id.clone(),
            });
            let full = page.len() < PAGE;
            for candidate in page {
                if !self.taking(scope) {
                    return Ok(taken);
                }
                if scope == Scope::Pinned && !candidate.pinned_here {
                    continue;
                }
                match self.take(&candidate, mode, scope, &mut memo).await {
                    Taken::Yes => taken += 1,
                    Taken::No => {}
                    Taken::Full => return Ok(taken),
                }
            }
            if full {
                break;
            }
        }
        Ok(taken)
    }

    /// Claim and start one candidate, if this instance may. A drain (see
    /// [`Engine::take_over`]) ends it with [`Taken::Full`].
    async fn take(
        &self, candidate: &Claimable, mode: ClaimMode, scope: Scope, memo: &mut Takeover,
    ) -> Taken {
        let storage = &self.inner.storage;
        let force = mode == ClaimMode::Force;
        // Only a read, so a drain may drop it.
        let read = tokio::select! {
            read = storage.get_task(&candidate.id) => read,
            () = self.until_not_taking(scope) => return Taken::Full,
        };
        let snapshot = match read {
            Ok(Some(task)) => task,
            Ok(None) => return Taken::No,
            Err(e) => {
                tracing::warn!(task = %candidate.id, error = %e, "could not read a task to take over");
                return Taken::No;
            }
        };
        // A cancelled task only needs its items finished, as cancelled: no
        // model, input or room needed.
        let finishing = candidate.state == TaskState::Cancelled;
        // Another node's local input, and that node is gone: it can only fail.
        let abandoned = candidate
            .abandoned_pin
            .clone()
            .filter(|_| !force && !finishing);
        let checked = !(force || finishing || abandoned.is_some());
        // A task nobody can run here: left for an instance that can, unless
        // nobody has run it for longer than the grace (none can, then).
        let mut unrunnable = None;
        if checked && let Err(why) = self.runs_here(&snapshot) {
            if !candidate.stale {
                tracing::info!(task = %snapshot.id, reason = %why, "can't run a task here; leaving it for another instance");
                memo.unrunnable.insert(snapshot.id.clone(), Instant::now());
                return Taken::No;
            }
            unrunnable = Some(why);
        }
        // This node's own local input: nobody else can run it, and it was
        // admitted here already, so the limits for new work don't apply.
        let limited = checked && unrunnable.is_none() && !candidate.pinned_here;
        let task = snapshot;
        let reservations = if limited {
            match self.reserve_task(&task) {
                Ok(r) => r,
                Err(EngineError::Overloaded {
                    reason: Overload::Model,
                    ..
                }) => return Taken::No,
                Err(_) => return Taken::Full,
            }
        } else {
            task.items
                .iter()
                .map(|item| self.reserve_resumed(&item.models))
                .collect()
        };

        // Not once a drain has begun meanwhile.
        if !self.taking(scope) {
            return Taken::Full;
        }
        let token = uuid::Uuid::new_v4().to_string();
        let sent = Instant::now();
        let attempts = match storage
            .claim_task(&task.id, &self.lease(&token), mode, self.pin_grace())
            .await
        {
            Ok(Some(attempts)) => attempts,
            // Claimed by someone else first, or changed meanwhile.
            Ok(None) => return Taken::No,
            Err(e) => {
                tracing::warn!(task = %task.id, error = %e, "could not claim a task");
                return Taken::No;
            }
        };
        let Some(run) = self.register(&task.id, token.clone(), sent) else {
            // Shutting down: the hand-back, which waits for this pass, hands
            // it back with the rest.
            self.inner
                .unreleased
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Held {
                    task_id: task.id.clone(),
                    token,
                });
            return Taken::Full;
        };
        // Read it again: it may have moved on between the read and the claim.
        // If that read fails (or a drain drops it), the earlier copy will do:
        // every write of the run is fenced and conditional.
        let read = tokio::select! {
            read = storage.get_task(&task.id) => Some(read),
            () = self.until_not_taking(scope) => None,
        };
        let task = match read {
            Some(Ok(Some(fresh))) => fresh,
            Some(Ok(None)) => return Taken::No,
            Some(Err(e)) => {
                tracing::warn!(task = %task.id, error = %e, "could not read a task again after claiming it");
                task
            }
            None => task,
        };
        tracing::info!(task = %task.id, attempts, "took over a task");
        let fails = abandoned.is_some() || unrunnable.is_some() || attempts > MAX_RESUME_ATTEMPTS;
        if fails && !self.taking(scope) {
            // Failing it takes a few writes: once draining, it is handed
            // back instead, for the next taker to fail (no attempt counted).
            self.unrelease_later(&run.ctl);
            return Taken::Full;
        }
        let runner = self.running(&run);
        // A task that can only fail is failed now (a few writes), and isn't
        // counted as resumed.
        if let Some(node) = abandoned {
            runner.fail_abandoned(&task, &node).await;
            drop(run);
            return Taken::No;
        }
        if let Some(why) = unrunnable {
            tracing::warn!(task = %task.id, reason = %why, "no instance has run this task for a long time and this one can't; failing it");
            let err = TaskError::new(
                ErrorKind::ModelUnavailable,
                format!("no instance sharing the database can run the task: {why}"),
            );
            runner.fail_unfinished(&task, err).await;
            drop(run);
            return Taken::No;
        }
        if attempts > MAX_RESUME_ATTEMPTS {
            tracing::warn!(task = %task.id, attempts, "exceeded resume cap; failing task");
            if let Err(e) = runner.fail_poison_task(&task).await {
                tracing::error!(task = %task.id, error = %e, "could not fail a poison task");
            }
            drop(run);
            return Taken::No;
        }
        let engine = self.clone();
        tokio::spawn(async move { engine.run_task(task, run, reservations).await });
        Taken::Yes
    }

    /// Hand a claim that never got a run back at once (the engine is
    /// stopping, so the shutdown's release wouldn't cover it).
    pub(crate) async fn release(&self, task_id: &str, token: &str) {
        let held = Held {
            task_id: task_id.to_string(),
            token: token.to_string(),
        };
        if let Err(e) = self.inner.storage.release_claims(&[held]).await {
            tracing::warn!(task = %task_id, error = %e, "could not hand a task back");
        }
    }

    /// Whether every unfinished item of `task` can run here: its models (or
    /// pipeline, unchanged) are configured and take its input.
    pub(crate) fn runs_here(&self, task: &Task) -> Result<(), String> {
        for item in task
            .items
            .iter()
            .filter(|i| !aggregate::item_terminal(i.state))
        {
            let run = match &item.pipeline {
                Some(name) => Run::Pipeline(name.clone()),
                None => Run::Models(item.models.clone()),
            };
            let (models, _) = self.resolve(&item.input, &run).map_err(|e| e.to_string())?;
            if models != item.models {
                return Err(format!(
                    "pipeline '{}' has other models here",
                    item.pipeline.as_deref().unwrap_or_default()
                ));
            }
        }
        Ok(())
    }

    /// Room for `task`'s unfinished items, under the limits that apply to new
    /// work (its finished items only take a place they give back at once).
    fn reserve_task(&self, task: &Task) -> Result<Vec<Reservation>, EngineError> {
        self.check_memory()?;
        task.items
            .iter()
            .map(|item| {
                if aggregate::item_terminal(item.state) {
                    Ok(self.reserve_resumed(&item.models))
                } else {
                    self.reserve(&item.models)
                }
            })
            .collect()
    }

    /// Fail a task whose input is local to `node`, which stopped before
    /// finishing it: nothing else can read that input.
    async fn fail_abandoned(&self, task: &Task, node: &str) {
        let what = match task.items.iter().map(|i| &i.input).next() {
            Some(Input::Bytes { .. }) => "was uploaded to",
            _ => "is a local file on",
        };
        let err = TaskError::fetch(format!(
            "the input {what} node {node}, which stopped before finishing the task; submit it again"
        ));
        self.fail_unfinished(task, err).await;
    }

    /// Fail every unfinished item of `task` with `err`, and roll it up.
    async fn fail_unfinished(&self, task: &Task, err: TaskError) {
        for (idx, item) in task.items.iter().enumerate() {
            if !aggregate::item_terminal(item.state) {
                self.fail_item(&task.id, idx, item, err.clone()).await;
            }
        }
        self.rollup_task_state(&task.id).await;
    }

    /// Stop every run and hand its claim back (a graceful stop): the tasks are
    /// claimable at once, and the next claim counts no resume attempt.
    pub(crate) async fn hand_back_all(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        // A takeover pass in progress ends at its next step (also on an
        // engine whose lifecycle never drains), and is waited out, so it
        // can't claim after this.
        self.inner.closed.notify_waiters();
        let _pass = self.inner.takeover.lock().await;
        // A stopped run writes nothing more (and its writes are fenced once its
        // claim is handed back), so there's no need to wait for it.
        let runs = self.runs();
        for run in &runs {
            self.lose(run);
        }
        let mut held: Vec<Held> = runs.iter().map(|r| r.held()).collect();
        // And those of runs stopped earlier for want of a renewal, not handed
        // back yet.
        held.append(
            &mut self
                .inner
                .unreleased
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        match self.inner.storage.release_claims(&held).await {
            Ok(n) if n > 0 => tracing::info!(tasks = n, "handed unfinished tasks back"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "could not hand tasks back"),
        }
    }
}

/// Whether `task` reads something only the node that accepted it can see:
/// an upload, or a local file.
pub(crate) fn pinned_input(task: &Task) -> bool {
    task.items.iter().any(|item| match &item.input {
        Input::Bytes { .. } => true,
        Input::Image(url) | Input::Video(url) | Input::Audio(url) => {
            apollo_media::fetch::is_local_source(&url.main)
                || url
                    .fallback
                    .as_deref()
                    .is_some_and(apollo_media::fetch::is_local_source)
        }
        Input::Text(_) => false,
    })
}
