//! Running a task under its claim, and finishing it.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Task, TaskState, WorkClass};
use apollo_domain::{ErrorKind, TaskError};
use apollo_storage::dto::PendingEvent;
use apollo_storage::{Delivery, Fence, StorageError};
use tokio::task::JoinHandle;

use super::held_claims::HeldGuard;
use super::{HeldLease, Scheduler, Start, StopCause};
use crate::admission::Admission;
use crate::error::EngineError;
use crate::live::Live;
use crate::runner::{JudgeSecret, RunEnd, TaskRun};
use crate::submit::Claim;

/// How often a run whose store failed is tried, its claim kept, before its
/// task is given back.
const RUN_TRIES: u32 = 3;

/// The wait before a failed run is tried again, times the tries so far.
const RETRY_AFTER: Duration = Duration::from_millis(250);

/// One run of a task by this main, with all it holds: its claim, its slot and
/// models, and its place in the admission. It gives them back when it drops.
pub(crate) struct Run {
    pub(crate) held: HeldGuard,
    pub(super) admission: Admission,
    pub(super) start: Start,
}

impl Drop for Run {
    fn drop(&mut self) {
        let lease = &self.held.lease;
        self.admission.release_claim(&lease.task_id, &lease.token);
    }
}

impl Scheduler {
    /// Whether this main has a subject secret and the database accepts it.
    pub(super) fn secret_accepted(&self) -> bool {
        self.judge_secret
            .as_ref()
            .is_some_and(JudgeSecret::accepted)
    }

    /// Starts the run of a task just held, of `judge` or a Classify of `class`.
    /// When the scheduler is stopping it gives the claim back instead: the stop
    /// has read the claims to give back already.
    pub(super) fn run_or_give_back(
        &self, task_id: &str, class: WorkClass, judge: Option<&JudgeName>, claim: Claim,
        mut start: Start,
    ) {
        // Once the claim has a run or is on the list to give back, the stop finds
        // it there.
        let storing = start.storing.take();
        let lease = Arc::new(HeldLease::new(
            task_id,
            claim.token,
            claim.claimed_at,
            claim.freed,
            CancelToken::new(),
        ));
        if let Some(run) = self.begin_run(&lease, class, judge, start) {
            drop(self.spawn_run(run, claim.ends_in));
            return;
        }
        let claims = self.shared.claims.clone();
        claims.give_back_later(&lease);
        drop(storing);
        tokio::spawn(async move { claims.give_back_now(&lease).await });
    }

    /// A run of the task that `lease` holds. `None` when the scheduler is
    /// stopping.
    pub(crate) fn begin_run(
        &self, lease: &Arc<HeldLease>, class: WorkClass, judge: Option<&JudgeName>, start: Start,
    ) -> Option<Run> {
        let held = self.shared.claims.enter(Arc::clone(lease))?;
        let admission = self.shared.admission.clone();
        admission.enter(
            &lease.task_id,
            &lease.token,
            class,
            judge,
            start.models.models(),
        );
        Some(Run {
            held,
            admission,
            start,
        })
    }

    /// Runs the task of `run`, which stops once `ends_in`, the time until the
    /// task's end time, has gone by.
    pub(super) fn spawn_run(&self, mut run: Run, ends_in: Option<Duration>) -> JoinHandle<()> {
        if let Some(left) = ends_in {
            run.held.end_after(left);
        }
        let scheduler = self.clone();
        tokio::spawn(async move { scheduler.run_held(run).await })
    }

    /// Runs the task as a [`TaskRun`] of its stored revision under its claim,
    /// and finishes it as the run ended.
    ///
    /// A run whose store failed is tried again in place, its claim kept and
    /// renewed meanwhile, up to [`RUN_TRIES`] times. After that its task is
    /// given back, and this main leaves it alone for a while. A task is given back
    /// too when a reload took a model it still needs, or when the database stopped
    /// accepting a judge's subject secret.
    async fn run_held(&self, run: Run) {
        let lease = &run.held.lease;
        let task_id = lease.task_id.as_str();
        let mut tries = 0;
        let error = loop {
            tries += 1;
            let error = match self.shared.store.get_task(task_id).await {
                Ok(Some(task)) if task.state == TaskState::Processing => {
                    match self.run_task(&run, &task).await {
                        Ok(()) => return,
                        Err(e) => e,
                    }
                }
                Ok(_) => {
                    tracing::info!(task = %task_id, "the task is over or no longer held; not running it");
                    return;
                }
                Err(e) => e.into(),
            };
            if !lease.renewed() || tries == RUN_TRIES {
                break error;
            }
            tracing::warn!(task = %task_id, %error, tries, "a task's run failed; trying it again");
            tokio::time::sleep(RETRY_AFTER * tries).await;
        };
        tracing::warn!(task = %task_id, %error, tries, "a task's run failed; giving the task back");
        self.shared.pauses.begin(task_id);
        self.shared.claims.give_back_now(lease).await;
    }

    /// One try of [`Scheduler::run_held`] on `task`, as read for it. An error is
    /// the store's failing under the run: the run may be tried again.
    async fn run_task(&self, held: &Run, task: &Task) -> Result<(), EngineError> {
        let lease = &held.held.lease;
        // The run starts and finishes on one snapshot, whatever a reload
        // swaps in meanwhile.
        let live = self.live();
        let judge = task.judge.as_ref();
        // One whose judge isn't configured here only fails, and needs no secret.
        let judges = judge.is_some_and(|name| live.judges.get(name).is_some());
        if judges && lease.stop_cause().is_none() && !self.secret_accepted() {
            tracing::info!(task = %task.id, "the database no longer accepts the subject secret; giving a judge's task back");
            self.shared.claims.give_back_now(lease).await;
            return Ok(());
        }
        let run = self.task_run(live, task, lease.fence(), &lease.cancel);
        // A task cancelled or overdue before its run is finished without
        // reading its plan or input.
        let outcome = if lease.stop_cause().is_some() {
            Ok(RunEnd::Cancelled)
        } else {
            match self.lacks_a_model(&run, held.start.models.models()).await {
                Ok(false) => run.run(lease.stopped()).await,
                Ok(true) => {
                    tracing::info!(task = %task.id, "a model of the task was removed since it was taken; giving it back");
                    self.shared.claims.give_back_now(lease).await;
                    return Ok(());
                }
                Err(error) => Err(error),
            }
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

    /// Whether the snapshot of `run` lacks a model that its task still has to run.
    /// `models` are all those of its plan, which were here when it was taken. The
    /// database is read only when one of them is gone.
    async fn lacks_a_model(
        &self, run: &TaskRun<'_>, models: &[String],
    ) -> Result<bool, EngineError> {
        let lacks = |models: &[String]| models.iter().any(|m| run.live().worker(m).is_err());
        if !lacks(models) {
            return Ok(false);
        }
        let revision = self.stored_revision(run).await?;
        Ok(lacks(&run.unfinished_models(&revision).await?))
    }

    /// A run of `task` on `live`.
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

    /// Finishes the task of `run`, held under `lease`, as the run came to `end`.
    /// Every end of a run goes through here: one whose claim is gone has nothing
    /// to finish, and one stopped by its end time fails with that error,
    /// whatever it came to.
    pub(super) async fn finish(
        &self, lease: &HeldLease, run: &TaskRun<'_>, end: RunEnd,
    ) -> Result<(), EngineError> {
        let end = if lease.lost() || end == RunEnd::Lost {
            RunEnd::Lost
        } else if lease.stop_cause() == Some(StopCause::Expired) {
            RunEnd::Expired(run.task().cut_off_error())
        } else {
            end
        };
        lease.set_ending(true);
        let finished = self.store_end(run, end).await;
        if finished.is_err() {
            lease.set_ending(false);
        }
        finished.map(drop)
    }

    /// Finishes the task of `run` as it `end`ed, counts it for its judge and
    /// delivers its FINISHED event from here when this main delivers. The state
    /// written, if this wrote one: a task that expired, and the outcomes and
    /// deadline misses of a judge, are counted once, where the finish was
    /// written. Every finish goes through here, of a run and outside one.
    pub(super) async fn store_end(
        &self, run: &TaskRun<'_>, end: RunEnd,
    ) -> Result<Option<TaskState>, EngineError> {
        let expired = matches!(end, RunEnd::Expired(_));
        let delivery = self.delivery(run.live());
        let finished = run.finish(end, &self.shared.admission, delivery).await?;
        // One whose cancel was stored first ends cancelled.
        if expired && finished == Some(TaskState::Failed) {
            self.services.task_expired(&run.task().place);
        }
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

    /// Whether a run's error fails its task: the task can't run on any
    /// main (its revision or input isn't stored, or is corrupt), as
    /// opposed to a store that failed for now.
    pub(super) fn fails_the_task(error: &EngineError) -> bool {
        matches!(
            error,
            EngineError::Precondition(_) | EngineError::Storage(StorageError::Corrupt(_))
        )
    }
}
