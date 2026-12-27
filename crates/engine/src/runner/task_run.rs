use std::fmt;
use std::path::Path;
use std::sync::Arc;

use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::Plan;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{Task, TaskKind};
use apollo_domain::{ErrorKind, TaskError};
use apollo_policy::Policy;
use apollo_storage::store::Storage;
use apollo_storage::{Fence, StorageError};

use super::cache::ContentCache;
use super::claimed_task::ClaimedTask;
use super::faults::Faults;
use super::judge_run::JudgeRun;
use super::judge_secret::JudgeSecret;
use super::plan_run::{PlanRun, RunEnd};
use super::run_services::RunServices;
use super::run_store::RunStore;
use super::upload_source::UploadSource;
use crate::error::EngineError;
use crate::live::Live;
use crate::scheduler::RunSlot;
use crate::uploads::Uploads;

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
    /// For a judge's run only: a Classify's gets none of it.
    judge_secret: Option<&'a JudgeSecret>,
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
            judge_secret: None,
            _slot: None,
        }
    }

    /// Judges under `secret`, which only a judge's run keeps. Without one, a
    /// judge's run can't conclude.
    pub(crate) fn with_judge_secret(mut self, secret: Option<&'a JudgeSecret>) -> Self {
        self.judge_secret = secret.filter(|_| self.task.kind == TaskKind::Judge);
        self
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

    /// What the task's stored revision says it runs.
    pub(crate) async fn revision(&self) -> Result<StoredRevision, EngineError> {
        Ok(match self.task.kind {
            TaskKind::Classify => StoredRevision::Plan(self.claimed_task().plan().await?),
            TaskKind::Judge => StoredRevision::Policy(Box::new(self.judge_run().policy().await?)),
        })
    }

    /// The models that the task's next stage still has to run, as its stored
    /// results have it; none when nothing is left to run. `revision` is the
    /// task's own.
    pub(crate) async fn next_models(
        &self, revision: &StoredRevision,
    ) -> Result<Vec<String>, EngineError> {
        match revision {
            StoredRevision::Plan(plan) => {
                let claimed = self.claimed_task();
                self.plan_run(&claimed).next_models(plan).await
            }
            StoredRevision::Policy(policy) => self.judge_run().next_models(policy).await,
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
            self.judge_secret,
        )
    }

    fn claimed_task(&self) -> ClaimedTask<'_> {
        ClaimedTask::new(self.store, self.task, self.fence)
    }

    fn plan_run<'r>(&'r self, claimed: &'r ClaimedTask<'r>) -> PlanRun<'r> {
        let cache = ContentCache::for_task(self.store, &self.live, self.task, self.fence);
        let uploads = UploadSource::Folder(Uploads::new(self.uploads.to_path_buf()));
        PlanRun::new(
            claimed,
            &self.live,
            self.task,
            self.cancel,
            uploads,
            Faults::Stored,
            self.services,
        )
        .with_cache(cache)
    }
}

/// What a task's revision holds: the compiled plan of a Classify, or the policy
/// of a judge's task.
pub(crate) enum StoredRevision {
    Plan(Plan),
    Policy(Box<Policy>),
}

impl StoredRevision {
    /// The models it runs, each once: all of the plan, or the text screens of
    /// the policy.
    pub(crate) fn models(&self) -> Vec<String> {
        match self {
            Self::Plan(plan) => plan.model_labels(),
            Self::Policy(policy) => policy.screens.model_labels(),
        }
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use apollo_domain::task::RunProfile;

    use super::*;
    use crate::judge::SecretWatch;
    use crate::testing::config::JUDGED;
    use crate::testing::live::TinyLive;
    use crate::testing::secret;
    use crate::testing::store::Scratch;

    #[tokio::test]
    async fn only_a_judges_run_keeps_the_subject_secret() {
        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        let (live, folders) = TinyLive::new(JUDGED).into_shared();
        let key = secret("1");
        let id = key.id().clone();
        let watch = SecretWatch::new(id, scratch.store(), "node", Duration::from_secs(1));
        let judge_secret = JudgeSecret::new(key, Arc::new(watch));
        let (cancel, services) = (CancelToken::new(), RunServices::default());

        for (kind, keeps) in [(TaskKind::Classify, false), (TaskKind::Judge, true)] {
            let task = Task::new("t", kind, "revision", RunProfile::Normal, None);
            let run = TaskRun::new(
                store.as_ref(),
                Arc::clone(&live),
                &task,
                Fence::Claim("claim"),
                &cancel,
                folders.dir(),
                &services,
            )
            .with_judge_secret(Some(&judge_secret));

            assert_eq!(run.judge_secret.is_some(), keeps, "{kind:?}");
        }
    }
}
