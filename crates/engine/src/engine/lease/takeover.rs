//! Taking over the tasks of instances that stopped.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use apollo_domain::{ErrorKind, Input, Task, TaskError, TaskState};
use apollo_storage::{ClaimMode, Claimable, Held, StorageError, TaskCursor};

use crate::error::{EngineError, Overload};
use crate::{Engine, Phase, Reservation, Run};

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

    /// Whether every unfinished item of `task` can run here: its models (or
    /// pipeline, unchanged) are configured and take its input.
    pub(crate) fn runs_here(&self, task: &Task) -> Result<(), String> {
        for item in task.items.iter().filter(|i| !i.state.is_terminal()) {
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
                if item.state.is_terminal() {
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
            if !item.state.is_terminal() {
                self.fail_item(&task.id, idx, item, err.clone()).await;
            }
        }
        self.rollup_task_state(&task.id).await;
    }
}
