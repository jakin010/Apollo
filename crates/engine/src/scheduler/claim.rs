//! Claiming the tasks nobody holds, and running a claimed task.

use std::time::{Duration, Instant};

use apollo_domain::task::{Task, TaskState};
use apollo_domain::{ErrorKind, TaskError};
use apollo_storage::dto::{Claim, ClaimQuery, Claimable, PendingEvent, TaskCursor};
use apollo_storage::{ClaimMode, Delivery, Fence, StorageError};
use tokio::task::JoinHandle;

use super::drain::Scope;
use super::{Registered, Scheduler};
use crate::error::{EngineError, Overload};
use crate::live::Live;
use crate::runner::{PlanRun, RunEnd};

/// Candidates read per page of a claim pass.
pub(super) const PAGE: usize = 64;

/// Pages a claim pass reads at most on a shared database (a forced one reads
/// them all).
pub(super) const PASS_PAGES: usize = 4;

/// How often a run whose store failed is tried, its claim kept, before its
/// task fails.
const RUN_TRIES: u32 = 3;

/// The wait before a failed run is tried again, times the tries so far.
const RETRY_AFTER: Duration = Duration::from_millis(250);

/// What became of one candidate of a claim pass.
enum Taken {
    Yes,
    No,
    /// No room for more work: the pass ends.
    Full,
}

impl Scheduler {
    /// One claim pass: claims and starts the tasks this node may take,
    /// oldest first, up to its room, and returns the ids taken. On a shared
    /// database those are the tasks never claimed or handed back and, once
    /// this node is settled (see [`Scheduler::claim_mode`]), those whose
    /// lease lapsed: a takeover. Such a pass reads [`PASS_PAGES`] pages at
    /// most, each read waiting a lease at most, and leaves another node's
    /// pinned task to its node for the pin's grace. On a database only this
    /// process uses (SQLite, at startup) every unfinished task is taken,
    /// whoever held it. One pass runs at a time.
    ///
    /// A task this node takes that it didn't admit takes a place in its
    /// admission: under the limits for new work on a shared database, unless
    /// its input is local here (it was admitted here before), its cancel was
    /// requested, or the takeover fails it; as resumed, whatever the limits,
    /// after a restart.
    ///
    /// A takeover reruns the task under its stored revision, keeping the
    /// steps an earlier run finished. It fails the task instead when its
    /// input is local to a node gone for longer than the pin's grace, when
    /// it crashed its holders more than [`MAX_RESUME_ATTEMPTS`] times, or
    /// when nobody has held it for that long and this node lacks a model it
    /// needs; a task this node lacks a model for is otherwise left out of
    /// its passes for a while, for an instance that has it, unless its cancel
    /// is requested meanwhile.
    ///
    /// A node that drains or stops takes nothing, and one drained by hand
    /// only its own pinned tasks, reading every page for them: nobody else
    /// can run them. A drain (or `apollo drain`, or a stop's hand-back) ends
    /// a pass going on at its next step: a read is dropped, and a candidate
    /// not claimed yet is left. A claim already sent lands, and its task runs
    /// or is handed back with the rest.
    ///
    /// [`MAX_RESUME_ATTEMPTS`]: super::takeover::MAX_RESUME_ATTEMPTS
    pub(crate) async fn claim_pass(&self) -> Result<Vec<String>, EngineError> {
        let _pass = self.shared.takeover.pass.lock().await;
        let mut taken = Vec::new();
        let Some(scope) = self.scope() else {
            return Ok(taken);
        };
        let mode = self.claim_mode();
        let mut after: Option<TaskCursor> = None;
        let mut looked_again = false;
        let mut pages = 0;
        // A pinned pass leaves out what it won't take, so it reads to the
        // end: its own tasks may sit behind more than a pass's pages.
        let all_pages = mode == ClaimMode::Force || scope == Scope::Pinned;
        loop {
            if (!all_pages && pages == PASS_PAGES) || !self.taking(scope) {
                break;
            }
            let query = ClaimQuery {
                running: self.runs().iter().map(|r| r.task_id.clone()).collect(),
                unrunnable: self.unrunnable_tasks(),
                after: after.clone(),
                ..ClaimQuery::new(mode, &self.shared.node, self.pin_grace(), PAGE)
            };
            let sent = Instant::now();
            // Only a read, so a drain may drop it.
            let page = tokio::select! {
                page = self.candidates(&query) => page?,
                () = self.until_not_taking(scope) => return Ok(taken),
            };
            // A read that took this long may have waited out an outage, and a
            // lease it found lapsed may have lapsed for want of the database:
            // its holder hands it back once the database answers. Look again
            // once such hand-backs have landed (holders retry every third of
            // a lease), and take what has lapsed then.
            if mode == ClaimMode::Expired && !looked_again && sent.elapsed() > self.renew_every() {
                tracing::warn!(took = ?sent.elapsed(), "looking for tasks to take over was slow; looking again in half a lease");
                looked_again = true;
                tokio::select! {
                    () = tokio::time::sleep(self.look_again_after()) => continue,
                    () = self.until_not_taking(scope) => return Ok(taken),
                }
            }
            pages += 1;
            let Some(last) = page.last() else { break };
            after = Some(TaskCursor {
                created_at: last.created_at,
                id: last.id.clone(),
            });
            let last_page = page.len() < PAGE;
            for candidate in page {
                if !self.taking(scope) {
                    return Ok(taken);
                }
                if scope == Scope::Pinned && !candidate.pinned_here {
                    continue;
                }
                match self.claim(&candidate, mode, scope).await {
                    Taken::Yes => taken.push(candidate.id),
                    Taken::No => {}
                    Taken::Full => return Ok(taken),
                }
            }
            if last_page {
                break;
            }
        }
        Ok(taken)
    }

    /// Claims and starts one candidate, if this node may, or fails it if a
    /// takeover can only fail it. A drain (see [`Scheduler::claim_pass`])
    /// ends it with [`Taken::Full`].
    async fn claim(&self, candidate: &Claimable, mode: ClaimMode, scope: Scope) -> Taken {
        let shared = &self.shared;
        let force = mode == ClaimMode::Force;
        // A cancelled task only needs finishing, as cancelled: no plan, input
        // or room needed.
        let finishing = candidate.state == TaskState::Cancelled;
        // Another node's input, and that node is gone: it can only fail.
        let abandoned = candidate
            .abandoned_pin
            .as_deref()
            .filter(|_| !force && !finishing);
        // Only a read, so a drain may drop it.
        let read = tokio::select! {
            read = shared.store.get_task(&candidate.id) => read,
            () = self.until_not_taking(scope) => return Taken::Full,
        };
        let task = match read {
            Ok(Some(task)) => task,
            Ok(None) => return Taken::No,
            Err(e) => {
                tracing::warn!(task = %candidate.id, error = %e, "could not read a task to claim");
                return Taken::No;
            }
        };
        let cancel = apollo_domain::cancel::CancelToken::new();
        let live = self.live();
        let reading = PlanRun::new(
            shared.store.as_ref(),
            &live,
            &task,
            Fence::Unchecked,
            &cancel,
            &shared.uploads,
            &self.services,
        );
        // A plan that can't be read takes a place for the task alone, and
        // its run fails the task.
        let plan = if finishing || abandoned.is_some() {
            None
        } else {
            match reading.plan().await {
                Ok(plan) => Some(plan),
                Err(e) => {
                    tracing::warn!(task = %task.id, error = %e, "could not read a task's plan");
                    None
                }
            }
        };
        // A task nobody can run here: left for an instance that can, unless
        // nobody has held it for longer than the grace (none can, then).
        let mut unrunnable = None;
        if let Some(plan) = plan.as_ref().filter(|_| !force) {
            match reading.missing_model(plan).await {
                Ok(None) => {}
                Ok(Some(model)) if !candidate.stale => {
                    tracing::info!(task = %task.id, model, "a model the task needs is not configured here; leaving it for another instance");
                    self.leave_unrunnable(&task.id);
                    return Taken::No;
                }
                Ok(Some(model)) => unrunnable = Some(model),
                Err(e) => {
                    tracing::warn!(task = %task.id, error = %e, "could not read a task's results to claim it");
                    return Taken::No;
                }
            }
        }
        let models: Vec<String> = plan
            .as_ref()
            .map(|plan| plan.models().into_iter().map(ToString::to_string).collect())
            .unwrap_or_default();
        let resumed = force
            || finishing
            || abandoned.is_some()
            || unrunnable.is_some()
            || candidate.pinned_here;
        let reservation = if resumed {
            shared.admission.admit_resumed(&models)
        } else {
            match shared.admission.admit(&live, &models) {
                Ok(reservation) => reservation,
                Err(EngineError::Overloaded {
                    reason: Overload::Model,
                    ..
                }) => return Taken::No,
                Err(_) => return Taken::Full,
            }
        };
        // Not once a drain has begun meanwhile.
        if !self.taking(scope) {
            return Taken::Full;
        }
        let token = uuid::Uuid::new_v4().to_string();
        let sent = Instant::now();
        let Claim { attempts, .. } = match shared
            .store
            .claim_task(&task.id, &self.lease(&token), mode, self.pin_grace())
            .await
        {
            Ok(Some(claim)) => claim,
            // Claimed by another first, or changed meanwhile.
            Ok(None) => return Taken::No,
            Err(e) => {
                tracing::warn!(task = %task.id, error = %e, "could not claim a task");
                return Taken::No;
            }
        };
        shared.admission.hold(&task.id, reservation);
        let registered = self.register(&task.id, token, sent, candidate.pinned_here);
        if finishing {
            registered.lease.cancel.cancel();
        } else if let Some(error) = self
            .takeover_failure(&task, abandoned, unrunnable.as_deref(), attempts)
            .await
        {
            if !self.taking(scope) {
                // Failing it takes a few writes: once draining, it is handed
                // back instead, for the next taker to fail.
                self.hand_back_later(&registered.lease);
                return Taken::Full;
            }
            self.fail_taken(&registered, &task, error).await;
            return Taken::No;
        }
        tracing::info!(task = %task.id, attempts, "claimed a task");
        drop(self.spawn_run(registered));
        Taken::Yes
    }

    pub(super) fn spawn_run(&self, registered: Registered) -> JoinHandle<()> {
        let scheduler = self.clone();
        tokio::spawn(async move { scheduler.run(registered).await })
    }

    /// Runs the claimed task as a [`PlanRun`] of its stored revision under
    /// its claim, and finishes it as the run ended. Its places in the
    /// admission are given back however the run ends.
    ///
    /// A run whose store failed is tried again in place, its claim kept and
    /// renewed meanwhile, up to [`RUN_TRIES`] times; after that its task
    /// fails with the last error, so its FINISHED event is written. A run
    /// whose claim is gone or no longer renewed stops at its failure
    /// instead: its claim is handed back unless it is lost.
    async fn run(&self, registered: Registered) {
        let lease = &registered.lease;
        let task_id = lease.task_id.as_str();
        let mut task: Option<Task> = None;
        let mut tries = 0;
        let error = loop {
            tries += 1;
            let error = match self.shared.store.get_task(task_id).await {
                Ok(Some(read)) if !read.state.is_terminal() => {
                    match self.run_task(&registered, task.insert(read)).await {
                        Ok(()) => return,
                        Err(e) => e,
                    }
                }
                Ok(_) => {
                    tracing::info!(task = %task_id, "task finished or deleted before its run; not running it");
                    self.shared.admission.release(task_id);
                    return;
                }
                Err(e) => e.into(),
            };
            if !lease.renewed() {
                tracing::warn!(task = %task_id, error = %error, "a task's run failed, and its claim is gone or no longer renewed; stopping it");
                self.give_up(&registered);
                return;
            }
            if tries == RUN_TRIES {
                break error;
            }
            tracing::warn!(task = %task_id, error = %error, tries, "a task's run failed; trying it again");
            tokio::time::sleep(RETRY_AFTER * tries).await;
        };
        let Some(task) = task else {
            tracing::warn!(task = %task_id, error = %error, "could not read a claimed task; handing it back");
            self.give_up(&registered);
            return;
        };
        tracing::warn!(task = %task_id, error = %error, tries, "a task's run kept failing; failing it");
        let end = RunEnd::Failed(TaskError::new(ErrorKind::Internal, error.to_string()));
        self.finish_run(&registered, &task, end).await;
    }

    /// One try of [`Scheduler::run`] on `task`, as read for it. An error is
    /// the store's failing under the run: the run may be tried again.
    async fn run_task(&self, registered: &Registered, task: &Task) -> Result<(), EngineError> {
        let shared = &self.shared;
        let lease = &registered.lease;
        // One of the `[app].max_concurrent` slots, held until the task is
        // finished; a run cancelled (or whose claim is lost) while it waits
        // needs none. The task stays queued meanwhile, its claim renewed, so
        // a drain hands it back as a run that hasn't begun.
        let _slot = self.run_slots.acquire(&lease.cancel).await;
        if !lease.cancel.is_cancelled()
            && !shared
                .store
                .set_task_state(&task.id, TaskState::Processing, lease.fence())
                .await?
        {
            tracing::info!(task = %task.id, "task finished, or its claim is gone; not running it");
            self.give_up(registered);
            return Ok(());
        }
        lease.start();
        // The run starts and finishes on one snapshot, whatever a reload
        // swaps in meanwhile.
        let live = self.live();
        let run = PlanRun::new(
            shared.store.as_ref(),
            &live,
            task,
            lease.fence(),
            &lease.cancel,
            &shared.uploads,
            &self.services,
        );
        // A task cancelled before its run is finished as cancelled without
        // reading its plan or input.
        let outcome = if lease.cancel.is_cancelled() {
            Ok(RunEnd::Cancelled)
        } else {
            run.run().await
        };
        let end = match outcome {
            // Stopped because the claim is gone: whatever it ended as, it
            // has nothing to finish.
            Ok(_) if lease.lost() => RunEnd::Lost,
            Ok(end) => end,
            Err(e) if Self::fails_the_task(&e) => {
                tracing::warn!(task = %task.id, error = %e, "the task can't run anywhere; failing it");
                RunEnd::Failed(TaskError::new(ErrorKind::Internal, e.to_string()))
            }
            Err(e) => return Err(e),
        };
        self.finish(registered, task, end, &live).await
    }

    /// Finishes `task`, claimed under `registered`, as its run `end`ed, and
    /// delivers its FINISHED event from here when this node claimed it. A
    /// finish that fails hands the claim back.
    pub(super) async fn finish_run(&self, registered: &Registered, task: &Task, end: RunEnd) {
        if let Err(e) = self.finish(registered, task, end, &self.live()).await {
            tracing::warn!(task = %task.id, error = %e, "could not finish a task; handing it back");
            self.give_up(registered);
        }
    }

    /// [`Scheduler::finish_run`] on `live`, the error left to the caller.
    async fn finish(
        &self, registered: &Registered, task: &Task, end: RunEnd, live: &Live,
    ) -> Result<(), EngineError> {
        let shared = &self.shared;
        let lease = &registered.lease;
        let run = PlanRun::new(
            shared.store.as_ref(),
            live,
            task,
            lease.fence(),
            &lease.cancel,
            &shared.uploads,
            &self.services,
        );
        let delivery = self.delivery(live);
        let finished = run.finish(end, &shared.admission, delivery).await?;
        if let (Some(state), Some(outbox), Delivery::Claim { .. }) =
            (finished, &self.outbox, delivery)
        {
            drop(outbox.deliver(PendingEvent {
                task_id: task.id.clone(),
                state,
            }));
        }
        Ok(())
    }

    /// The run ends here without finishing its task: its places are given
    /// back, and its claim, unless it is gone, is handed back.
    fn give_up(&self, registered: &Registered) {
        if registered.lease.lost() {
            self.shared.admission.release(&registered.lease.task_id);
        } else {
            self.hand_back_later(&registered.lease);
        }
    }

    /// Whether a run's error fails its task: the task can't run on any
    /// instance (its revision or input isn't stored, or is corrupt), as
    /// opposed to a store that failed for now.
    fn fails_the_task(error: &EngineError) -> bool {
        matches!(
            error,
            EngineError::Precondition(_) | EngineError::Storage(StorageError::Corrupt(_))
        )
    }
}
