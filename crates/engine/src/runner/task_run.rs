use std::fmt;
use std::path::Path;
use std::sync::Arc;

use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::Plan;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Task, TaskKind};
use apollo_domain::{ErrorKind, TaskError};
use apollo_storage::store::Storage;
use apollo_storage::{Fence, StorageError};

use super::cache::ContentCache;
use super::claimed_task::ClaimedTask;
use super::judge_run::JudgeRun;
use super::plan_run::{PlanRun, RunEnd};
use super::run_services::RunServices;
use super::run_store::RunStore;
use crate::error::EngineError;
use crate::live::Live;
use crate::scheduler::RunSlot;

/// One run of a task, whatever its kind: the one place that decides what a
/// Classify and a Judge task run as. It holds its snapshot and, when it runs,
/// its run slot, which goes with it. One built only to read what the task
/// needs, or to finish it, has no slot.
pub(crate) struct TaskRun<'a> {
    pub(super) store: &'a dyn Storage,
    live: Arc<Live>,
    pub(super) task: &'a Task,
    pub(super) fence: Fence<'a>,
    cancel: &'a CancelToken,
    /// Where the server stages uploads.
    pub(super) uploads: &'a Path,
    services: &'a RunServices,
    _slot: Option<RunSlot>,
}

impl<'a> TaskRun<'a> {
    pub(crate) fn new(
        store: &'a dyn Storage, live: Arc<Live>, task: &'a Task, fence: Fence<'a>,
        cancel: &'a CancelToken, uploads: &'a Path, services: &'a RunServices,
    ) -> Self {
        Self {
            store,
            live,
            task,
            fence,
            cancel,
            uploads,
            services,
            _slot: None,
        }
    }

    /// Holds `slot` until the run is dropped; `None` for a run stopped
    /// before it got one.
    pub(crate) fn with_slot(mut self, slot: Option<RunSlot>) -> Self {
        self._slot = slot;
        self
    }

    pub(crate) fn task(&self) -> &Task {
        self.task
    }

    /// The snapshot the run starts and finishes on.
    pub(crate) fn live(&self) -> &Live {
        &self.live
    }

    /// Runs the task. An error is the store's failing under it, or a task
    /// that can't run on any instance. A judge's run is dropped as soon as
    /// `stopped` ends, whatever it waits for; a Classify's looks at its cancel
    /// token and stores its running steps as cancelled first.
    pub(crate) async fn run(
        &self, stopped: impl Future<Output = ()>,
    ) -> Result<RunEnd, EngineError> {
        match self.task.kind {
            TaskKind::Classify => self.plan_run(&self.claimed_task()).run().await,
            TaskKind::Judge => {
                if self.task.judge.is_none() {
                    return Err(StorageError::Corrupt(format!(
                        "the judge task `{}` names no judge",
                        self.task.id
                    ))
                    .into());
                }
                if let Some(missing) = self.missing_judge() {
                    return Ok(RunEnd::Failed(missing.into()));
                }
                tokio::select! {
                    biased;
                    () = stopped => Ok(RunEnd::Cancelled),
                    end = async { self.judge_run().run().await } => end,
                }
            }
        }
    }

    /// The compiled plan of a Classify's stored revision; `None` for a judge
    /// task, whose revision is a policy and isn't read.
    pub(crate) async fn plan(&self) -> Result<Option<Plan>, EngineError> {
        match self.task.kind {
            TaskKind::Classify => self.claimed_task().plan().await.map(Some),
            TaskKind::Judge => Ok(None),
        }
    }

    /// The models the task takes a place under, given its [`TaskRun::plan`].
    pub(crate) fn models(&self, plan: Option<&Plan>) -> Vec<String> {
        match (self.task.kind, plan) {
            (TaskKind::Classify, Some(plan)) => plan.model_labels(),
            (TaskKind::Classify, None) | (TaskKind::Judge, _) => Vec::new(),
        }
    }

    /// What the task still needs and this instance lacks: its judge, or a
    /// model of `plan` or of the judge's policy. Without its plan nothing is
    /// missing for a Classify. A model counts only when there are `others` that
    /// may have it: alone, the task runs up to the model.
    pub(crate) async fn missing(
        &self, plan: Option<&Plan>, others: bool,
    ) -> Result<Option<Missing>, EngineError> {
        match (self.task.kind, plan) {
            (TaskKind::Classify, Some(plan)) if others => {
                let claimed = self.claimed_task();
                let model = self.plan_run(&claimed).missing_model(plan).await?;
                Ok(model.map(Missing::Model))
            }
            (TaskKind::Classify, _) => Ok(None),
            (TaskKind::Judge, _) => match self.missing_judge() {
                None if others => {
                    let model = self.judge_run().missing_model().await?;
                    Ok(model.map(Missing::Model))
                }
                missing => Ok(missing),
            },
        }
    }

    /// The task's judge, unless it is configured here. `None` too when the
    /// stored task names none, which its run fails.
    fn missing_judge(&self) -> Option<Missing> {
        let judge = self.task.judge.as_ref()?;
        let here = self.live.judges.get(judge).is_some();
        (!here).then(|| Missing::Judge(judge.clone()))
    }

    pub(super) fn judge_run(&self) -> JudgeRun<'_> {
        JudgeRun::new(
            self.store, &self.live, self.task, self.fence, self.cancel, self.services,
        )
    }

    fn claimed_task(&self) -> ClaimedTask<'_> {
        ClaimedTask::new(self.store, self.task, self.fence)
    }

    fn plan_run<'r>(&'r self, claimed: &'r ClaimedTask<'r>) -> PlanRun<'r> {
        let cache = ContentCache::for_task(self.store, &self.live, self.task, self.fence);
        PlanRun::new(
            claimed, cache, &self.live, self.task, self.cancel, self.uploads, self.services,
        )
    }
}

/// What a task needs and this instance isn't configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Missing {
    Model(String),
    Judge(JudgeName),
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(model) => write!(f, "model `{model}`"),
            Self::Judge(judge) => write!(f, "judge `{judge}`"),
        }
    }
}

/// The error of a task no instance can run for want of it.
impl From<Missing> for TaskError {
    fn from(missing: Missing) -> Self {
        let message = match &missing {
            Missing::Model(_) => format!(
                "no instance sharing the database can run the task: {missing} is not configured on this one"
            ),
            Missing::Judge(_) => {
                format!("{missing} is not configured on any instance sharing the database")
            }
        };
        Self::new(ErrorKind::ModelUnavailable, message)
    }
}
