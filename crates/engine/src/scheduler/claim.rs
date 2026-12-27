//! Claiming the tasks nobody holds, and running a claimed task.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::cancel::CancelToken;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Task, TaskKind, TaskState, WorkClass};
use apollo_domain::{ErrorKind, TaskError};
use apollo_storage::dto::{Claim, ClaimQuery, Claimable, PendingEvent, TaskCursor};
use apollo_storage::{ClaimMode, Delivery, Fence, StorageError};
use tokio::task::JoinHandle;

use super::drain::Scope;
use super::takeover::PassTime;
use super::{Registered, RunLease, RunSlot, Scheduler, StopCause};
use crate::admission::Reservation;
use crate::error::{EngineError, Overload};
use crate::judge::Judge;
use crate::lifecycle::Phase;
use crate::live::Live;
use crate::runner::{JudgeSecret, RunEnd, TaskRun};

/// Candidates read per page of a claim pass.
pub(super) const PAGE: usize = 64;

/// Pages a claim pass reads at most (a forced one, at a start on SQLite,
/// reads them all).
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
    /// No room for tasks of this class: the pass goes on for the other.
    NoRoom(WorkClass),
    /// Memory in use is over its limit, or a drain began: the pass ends.
    End,
}

impl Scheduler {
    /// The claim pass of a start: claims and starts the tasks this node may
    /// take, oldest first, up to its room, and returns the ids taken. On a
    /// database only this process uses (SQLite) those are all the unfinished
    /// ones, whoever held them, so no claim may be this process's own yet.
    /// On a shared one it is a [`Scheduler::later_pass`].
    ///
    /// A later pass takes the tasks never claimed or handed back and, on a
    /// shared database once this node is settled (see
    /// [`Scheduler::claim_mode`]), those whose lease lapsed: a takeover. It
    /// reads [`PASS_PAGES`] pages at most, each read waiting a lease at most,
    /// and leaves another node's pinned task to its node for the pin's grace
    /// ([`Scheduler::pin_grace`]). One pass runs at a time.
    ///
    /// A task this node takes that it didn't admit takes a place in its
    /// admission: under the limits for new work, unless its input is local
    /// here (it was admitted here before), its cancel was requested, or the
    /// takeover fails it; as resumed, whatever the limits, at a start on a
    /// database only this process uses.
    ///
    /// Every pass starts out asking for both classes of work. At the first
    /// refusal by a class's limit it stops asking for that class: later pages
    /// leave its tasks out, and those on the page at hand are left unread,
    /// except the ones that may need no room. It goes on with neither class
    /// too: a task whose cancel was requested, say, still comes back. A
    /// model's limit only leaves the task at hand, unless `[app].max_pending`
    /// is reached too, and the memory limit ends the pass.
    ///
    /// A judge's task takes a place under its judge's own limit only, and the
    /// tasks of a judge that is full, or can't run here because the database
    /// doesn't accept this node's subject secret, are left out; other work goes
    /// on, and a page that holds nothing else doesn't count as one read. On a
    /// shared database this node takes such a task all the same once nobody has
    /// held it for half the grace, so no instance without the judge fails it.
    ///
    /// A takeover reruns the task under its stored revision, keeping the
    /// steps an earlier run finished. It fails the task instead when its
    /// input is local to a node gone for longer than the pin's grace, when
    /// it crashed its holders more than [`MAX_RESUME_ATTEMPTS`] times, or
    /// when nobody has held it for that long and this node lacks a model it
    /// needs or its judge; a task this node lacks one for is otherwise left
    /// out of its passes for a while, for an instance that has it, unless its
    /// cancel is requested or its deadline passes meanwhile. A passed deadline
    /// fails the task before any of these is looked at, and a requested cancel
    /// comes before the deadline. Where no other instance exists, a task
    /// whose judge is missing fails at once, one that lacks a model runs up to
    /// it, and an input pinned to another node is read like any other: it is
    /// this machine's, under an earlier name.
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
        self.pass(PassTime::Start).await
    }

    /// A claim pass at any time after the start's
    /// ([`Scheduler::claim_pass`]): it takes no claim this process may hold.
    pub(super) async fn later_pass(&self) -> Result<Vec<String>, EngineError> {
        self.pass(PassTime::Later).await
    }

    async fn pass(&self, time: PassTime) -> Result<Vec<String>, EngineError> {
        let _pass = self.shared.takeover.pass.lock().await;
        let mut taken = Vec::new();
        let Some(scope) = self.scope() else {
            return Ok(taken);
        };
        let mode = self.claim_mode(time);
        let mut after: Option<TaskCursor> = None;
        let mut looked_again = false;
        let mut pages = 0;
        let mut full: Vec<WorkClass> = Vec::new();
        // A pinned pass leaves out what it won't take, so it reads to the
        // end: its own tasks may sit behind more than a pass's pages.
        let all_pages = mode == ClaimMode::Force || scope == Scope::Pinned;
        loop {
            if (!all_pages && pages == PASS_PAGES) || !self.taking(scope) {
                break;
            }
            let judges = self.live().judges.all();
            let query = ClaimQuery {
                running: self.runs().iter().map(|r| r.task_id.clone()).collect(),
                unrunnable: self.unrunnable_tasks(),
                after: after.clone(),
                interactive: !full.contains(&WorkClass::Interactive),
                bulk: !full.contains(&WorkClass::Bulk),
                judges_with_room: judges
                    .iter()
                    .filter(|(name, judge)| self.judge_has_room(name, judge))
                    .map(|(name, _)| name.clone())
                    .collect(),
                judges_here: judges.into_iter().map(|(name, _)| name).collect(),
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
            // With no other instance a full judge's tasks come back as well.
            if !page.iter().all(|c| self.waits_for_judge(c, mode)) {
                pages += 1;
            }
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
                if full.contains(&candidate.class) && self.needs_room(&candidate) {
                    continue;
                }
                if self.waits_for_judge(&candidate, mode) {
                    continue;
                }
                match self.claim(&candidate, mode, scope).await {
                    Taken::Yes => taken.push(candidate.id),
                    Taken::No => {}
                    Taken::NoRoom(class) => full.push(class),
                    Taken::End => return Ok(taken),
                }
            }
            if last_page {
                break;
            }
        }
        Ok(taken)
    }

    /// Whether `candidate` is only taken with room for its class, as far as
    /// its row tells: a Classify to run, not to end (cancelled, overdue), that
    /// wasn't admitted here before. On a shared database one nobody has held
    /// for the grace may need none: its input may be gone, or its model
    /// missing everywhere, and it is then failed.
    fn needs_room(&self, candidate: &Claimable) -> bool {
        let may_only_fail =
            self.shared.store.shared() && (candidate.stale || candidate.abandoned_pin.is_some());
        candidate.kind == TaskKind::Classify
            && candidate.state != TaskState::Cancelled
            && !candidate.past_deadline
            && !candidate.pinned_here
            && !may_only_fail
    }

    /// Whether this node can take one more task of `judge`, named `name`. An
    /// accepted task brings its policy and copies along, so a problem with the
    /// judge's policy or blocklists doesn't matter.
    fn judge_has_room(&self, name: &JudgeName, judge: &Judge) -> bool {
        self.secret_accepted() && !self.shared.admission.judge_full(name, judge)
    }

    /// Whether this node has a subject secret and the database accepts it.
    pub(super) fn secret_accepted(&self) -> bool {
        self.judge_secret
            .as_ref()
            .is_some_and(JudgeSecret::accepted)
    }

    /// Ends once [`Scheduler::secret_accepted`] holds: never on a node
    /// without a subject secret.
    async fn until_secret_accepted(&self) {
        match &self.judge_secret {
            Some(secret) => secret.until_accepted().await,
            None => std::future::pending().await,
        }
    }

    /// Whether `candidate` is left because its judge, configured here, has no
    /// room for it now.
    fn waits_for_judge(&self, candidate: &Claimable, mode: ClaimMode) -> bool {
        let needs_none = mode == ClaimMode::Force
            || candidate.state == TaskState::Cancelled
            || candidate.past_deadline
            || self.long_unheld(candidate);
        let Some(name) = candidate.judge.as_ref().filter(|_| !needs_none) else {
            return false;
        };
        let judge = self.live().judges.get(name);
        judge.is_some_and(|judge| !self.judge_has_room(name, &judge))
    }

    /// Whether `candidate` is a judge's task that others may soon fail for want
    /// of its judge.
    fn long_unheld(&self, candidate: &Claimable) -> bool {
        self.shared.store.shared() && candidate.kind == TaskKind::Judge && candidate.half_grace
    }

    /// The place `task` takes in the admission on `live`: whatever the limits
    /// when `resumed`.
    fn admit(
        &self, live: &Live, task: &Task, models: &[String], resumed: bool,
    ) -> Result<Reservation, EngineError> {
        let admission = &self.shared.admission;
        let Some(name) = &task.judge else {
            // One of a judge that names none is only failed by its run.
            return if resumed || task.kind == TaskKind::Judge {
                Ok(admission.admit_resumed(task.class, models))
            } else {
                admission.admit(live, task.class, models)
            };
        };
        match live.judges.get(name).filter(|_| !resumed) {
            Some(judge) => admission.admit_judge(live, name, &judge),
            None => Ok(admission.admit_resumed_judge(name)),
        }
    }

    /// Claims and starts one candidate, if this node may, or fails it if a
    /// takeover can only fail it. A drain (see [`Scheduler::claim_pass`])
    /// ends it with [`Taken::End`].
    async fn claim(&self, candidate: &Claimable, mode: ClaimMode, scope: Scope) -> Taken {
        let shared = &self.shared;
        let force = mode == ClaimMode::Force;
        // Whether another instance may have what this one lacks.
        let others = shared.store.shared();
        // A cancelled task only needs finishing, as cancelled: no plan, input
        // or room needed.
        let finishing = candidate.state == TaskState::Cancelled;
        // Another node's input, and that node is gone: it can only fail.
        let abandoned = candidate
            .abandoned_pin
            .as_deref()
            .filter(|_| others && !finishing);
        // Only a read, so a drain may drop it.
        let read = tokio::select! {
            read = shared.store.get_task(&candidate.id) => read,
            () = self.until_not_taking(scope) => return Taken::End,
        };
        let task = match read {
            Ok(Some(task)) => task,
            Ok(None) => return Taken::No,
            Err(e) => {
                tracing::warn!(task = %candidate.id, error = %e, "could not read a task to claim");
                return Taken::No;
            }
        };
        let cancel = CancelToken::new();
        let live = self.live();
        let reading = self.task_run(Arc::clone(&live), &task, Fence::Unchecked, &cancel);
        // Only ended, whatever it needs.
        let ending = finishing || candidate.past_deadline || abandoned.is_some();
        // A plan that can't be read takes a place for the task alone, and
        // its run fails the task.
        let plan = if ending {
            None
        } else {
            reading.plan().await.unwrap_or_else(|e| {
                tracing::warn!(task = %task.id, error = %e, "could not read a task's plan");
                None
            })
        };
        // Something the task needs is not here: left for an instance that has
        // it, unless nobody has held it for longer than the grace (none has,
        // then) or there is no other instance.
        let missing = if ending {
            None
        } else {
            match reading.missing(plan.as_ref(), others).await {
                Ok(missing) => missing,
                Err(e) if Self::fails_the_task(&e) => {
                    tracing::warn!(task = %task.id, error = %e, "a task can't run anywhere; its run will fail it");
                    None
                }
                Err(e) => {
                    tracing::warn!(task = %task.id, error = %e, "could not read a task's results to claim it");
                    return Taken::No;
                }
            }
        };
        if let Some(missing) = missing.as_ref().filter(|_| others && !candidate.stale) {
            tracing::info!(task = %task.id, %missing, "what the task needs is not configured here; leaving it for another instance");
            self.leave_unrunnable(&task.id);
            return Taken::No;
        }
        let models = reading.models(plan.as_ref());
        let resumed = force
            || ending
            || missing.is_some()
            || candidate.pinned_here
            || self.long_unheld(candidate);
        let reservation = match self.admit(&live, &task, &models, resumed) {
            Ok(reservation) => reservation,
            Err(EngineError::Overloaded { reason, .. }) => {
                return match reason {
                    Overload::Queue | Overload::Bulk => Taken::NoRoom(task.class),
                    // A full model is reported ahead of a full queue.
                    Overload::Model if shared.admission.taken().interactive_full(&live) => {
                        Taken::NoRoom(task.class)
                    }
                    Overload::Model | Overload::Judge => Taken::No,
                    Overload::Memory => Taken::End,
                };
            }
            Err(_) => return Taken::End,
        };
        // Not once a drain has begun meanwhile.
        if !self.taking(scope) {
            return Taken::End;
        }
        let token = uuid::Uuid::new_v4().to_string();
        let sent = Instant::now();
        let Claim {
            attempts,
            deadline_in,
        } = match shared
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
        let mut registered = self.register(&task.id, token, sent, candidate.pinned_here);
        // The cancel comes before the deadline: the first cause stays.
        if finishing {
            registered.lease.stop(StopCause::Cancelled);
        }
        if let Some(left) = deadline_in {
            registered.arm_deadline(left);
        }
        if !finishing
            && let Some(error) = self
                .takeover_failure(&registered.lease, &task, abandoned, missing, attempts)
                .await
        {
            if !self.taking(scope) {
                // Failing it takes a few writes: once draining, it is handed
                // back instead, for the next taker to fail.
                self.hand_back_later(&registered.lease);
                return Taken::End;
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

    /// Runs the claimed task as a [`TaskRun`] of its stored revision under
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
        // The secret a judge needs, then one of the `[app].max_concurrent`
        // slots, which the run holds until
        // its task is finished; a run stopped while it waits leaves its line
        // and needs none. The task stays queued meanwhile, its claim renewed,
        // so a drain hands it back as a run that hasn't begun.
        let slot = tokio::select! {
            biased;
            () = lease.stopped() => None,
            slot = self.run_slot(task) => {
                if slot.is_none() {
                    tracing::info!(task = %task.id, "draining: handing back a judge's task that waits for its subject secret");
                    // The drain waits for this run, so for the hand-back too.
                    let _ = self.hand_back_now(lease.held()).await;
                    return Ok(());
                }
                slot
            }
        };
        if lease.stop_cause().is_none()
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
        let run = self
            .task_run(self.live(), task, lease.fence(), &lease.cancel)
            .with_slot(slot);
        // A task cancelled or overdue before its run is finished without
        // reading its plan or input.
        let outcome = if lease.stop_cause().is_some() {
            Ok(RunEnd::Cancelled)
        } else {
            run.run(lease.stopped()).await
        };
        let end = match outcome {
            Ok(end) => end,
            Err(e) if Self::fails_the_task(&e) => {
                tracing::warn!(task = %task.id, error = %e, "the task can't run anywhere; failing it");
                RunEnd::Failed(TaskError::new(ErrorKind::Internal, e.to_string()))
            }
            Err(e) => return Err(e),
        };
        self.finish(lease, &run, end).await
    }

    /// A run slot for `task`. A judge's waits first until the database accepts
    /// this node's subject secret, and holds no slot meanwhile; one whose judge
    /// isn't configured here only fails, and needs no secret. `None` when a
    /// stop's drain began while it waits for the secret, which may never come.
    async fn run_slot(&self, task: &Task) -> Option<RunSlot> {
        let judge = task.judge.as_ref();
        let judges = judge.is_some_and(|name| self.live().judges.get(name).is_some());
        loop {
            if judges {
                tokio::select! {
                    biased;
                    () = self.until_secret_accepted() => {}
                    () = self.lifecycle.reached(Phase::Draining) => return None,
                }
            }
            let slot = self.run_slots.acquire(task.class).await;
            // Another secret may have been accepted while it stood in line.
            if !judges || self.secret_accepted() {
                return Some(slot);
            }
        }
    }

    /// A run of `task` on `live`, without a slot.
    pub(super) fn task_run<'a>(
        &'a self, live: Arc<Live>, task: &'a Task, fence: Fence<'a>, cancel: &'a CancelToken,
    ) -> TaskRun<'a> {
        let shared = &self.shared;
        TaskRun::new(
            shared.store.as_ref(),
            live,
            task,
            fence,
            cancel,
            &shared.uploads,
            &self.services,
        )
        .with_judge_secret(self.judge_secret.as_ref())
    }

    /// Finishes `task`, claimed under `registered`, as its run `end`ed, and
    /// delivers its FINISHED event from here when this node claimed it. A
    /// finish that fails hands the claim back.
    pub(super) async fn finish_run(&self, registered: &Registered, task: &Task, end: RunEnd) {
        let lease = &registered.lease;
        let run = self.task_run(self.live(), task, lease.fence(), &lease.cancel);
        if let Err(e) = self.finish(lease, &run, end).await {
            tracing::warn!(task = %task.id, error = %e, "could not finish a task; handing it back");
            self.give_up(registered);
        }
    }

    /// [`Scheduler::finish_run`] on `run`, held under `lease`, the error left
    /// to the caller. Every end of a run goes through here, so a lost claim
    /// and a passed deadline ([`RunLease::end`]) hold for all of them, and a
    /// judge's outcomes and deadline misses are counted once, where the finish
    /// was written.
    async fn finish(
        &self, lease: &RunLease, run: &TaskRun<'_>, end: RunEnd,
    ) -> Result<(), EngineError> {
        self.store_end(run, lease.end(run.task(), end)).await?;
        Ok(())
    }

    /// Finishes the task of `run` as it `end`ed, counts it for its judge and
    /// delivers its FINISHED event. The state written, if this wrote one.
    pub(super) async fn store_end(
        &self, run: &TaskRun<'_>, end: RunEnd,
    ) -> Result<Option<TaskState>, EngineError> {
        let expired = matches!(end, RunEnd::Expired(_));
        let delivery = self.delivery(run.live());
        let finished = run.finish(end, &self.shared.admission, delivery).await?;
        if let Some(state) = finished
            && let Some(name) = &run.task().judge
            && let Some(judge) = run.live().judges.get(name)
        {
            judge.cell.count_finish(state, expired);
        }
        if let (Some(state), Some(outbox), Delivery::Claim { .. }) =
            (finished, &self.outbox, delivery)
        {
            drop(outbox.deliver(PendingEvent {
                task_id: run.task().id.clone(),
                state,
            }));
        }
        Ok(finished)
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
    pub(super) fn fails_the_task(error: &EngineError) -> bool {
        matches!(
            error,
            EngineError::Precondition(_) | EngineError::Storage(StorageError::Corrupt(_))
        )
    }
}
