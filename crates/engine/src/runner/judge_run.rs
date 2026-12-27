use std::fmt;

use apollo_domain::cancel::CancelToken;
use apollo_domain::subject::{PartId, SourceCopy, Subject};
use apollo_domain::task::{StepResult, Task};
use apollo_domain::{ErrorKind, TaskError, TaskState};
use apollo_policy::{AuditKey, JudgeInput, OnMissing, Policy};
use apollo_storage::store::Storage;
use apollo_storage::{Fence, Finish, StorageError, TaskSpec};

use super::judge_secret::JudgeSecret;
use super::plan_run::RunEnd;
use super::run_services::RunServices;
use super::screen_run::{ScreenRun, ScreenStop};
use crate::admission::{Admission, RunningMark};
use crate::error::EngineError;
use crate::live::Live;
use crate::submit::UnreadParts;

/// One run of a judge task, under the policy stored as its revision: nothing
/// comes from its judge in the config in force.
pub(super) struct JudgeRun<'a> {
    store: &'a dyn Storage,
    live: &'a Live,
    task: &'a Task,
    fence: Fence<'a>,
    cancel: &'a CancelToken,
    services: &'a RunServices,
    /// `None` on an instance without one, which has no judges.
    secret: Option<&'a JudgeSecret>,
}

/// What a run finishes its task with. A judged task counts as running until
/// this drops.
pub(super) struct Outcome {
    pub(super) finish: Finish,
    _running: Option<RunningMark>,
}

impl From<Finish> for Outcome {
    fn from(finish: Finish) -> Self {
        Self {
            finish,
            _running: None,
        }
    }
}

/// A judge task's policy and subject, and the result of every text screen.
#[derive(Clone, PartialEq)]
pub(crate) struct ScreenedSubject {
    policy: Policy,
    subject: Subject,
    screens: Vec<StepResult>,
}

// A screen's result says what is in the caller's text, so only their number is
// shown.
impl fmt::Debug for ScreenedSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            policy: _,
            subject,
            screens,
        } = self;
        f.debug_struct("ScreenedSubject")
            .field("subject", subject)
            .field("screens", &screens.len())
            .finish_non_exhaustive()
    }
}

impl<'a> JudgeRun<'a> {
    pub(super) fn new(
        store: &'a dyn Storage, live: &'a Live, task: &'a Task, fence: Fence<'a>,
        cancel: &'a CancelToken, services: &'a RunServices, secret: Option<&'a JudgeSecret>,
    ) -> Self {
        Self {
            store,
            live,
            task,
            fence,
            cancel,
            services,
            secret,
        }
    }

    /// Runs the text screens an earlier run left. [`JudgeRun::conclude`] judges
    /// what they gave.
    pub(super) async fn run(&self) -> Result<RunEnd, EngineError> {
        let policy = self.policy().await?;
        let subject = self.subject().await?;
        match self.screen_run().run(&policy, &subject).await {
            Ok(screens) => Ok(RunEnd::Screened(Box::new(ScreenedSubject {
                policy,
                subject,
                screens,
            }))),
            Err(ScreenStop::Ended(end)) => Ok(end),
            Err(ScreenStop::Error(error)) => Err(error),
        }
    }

    /// What the task finishes with: its judgement over the copies its sources
    /// still have now, or, when its policy takes no missing result, the failure
    /// that names each field and part with one. The finish only applies while
    /// the task has as many copies; otherwise conclude again. The task counts
    /// as running in `admission` from its evaluation until the outcome drops.
    pub(super) async fn conclude(
        &self, screened: &ScreenedSubject, admission: &Admission,
    ) -> Result<Outcome, EngineError> {
        let ScreenedSubject {
            policy,
            subject,
            screens,
        } = screened;
        let mut copies = 0;
        let mut sources: Vec<(PartId, Option<SourceCopy>)> = Vec::new();
        for source in self.store.task_refs(&self.task.id).await? {
            let part = subject.parts.get(source.part as usize).ok_or_else(|| {
                StorageError::Corrupt(format!(
                    "task `{}` has a source for a part its subject lacks",
                    self.task.id
                ))
            })?;
            copies += u32::from(source.copy.is_some());
            sources.push((part.id.clone(), source.copy));
        }
        let running = admission.start_running(&self.task.id);
        let evaluation = policy.evaluate(&JudgeInput {
            subject,
            screens,
            sources: &sources,
        });
        if policy.on_missing == OnMissing::Fail {
            let unread = UnreadParts::of_coverage(subject, &evaluation.coverage);
            if !unread.is_empty() {
                return Ok(Outcome {
                    finish: Finish {
                        error: Some(TaskError::new(ErrorKind::Internal, unread.to_string())),
                        ..Finish::new(TaskState::Failed)
                    },
                    _running: running,
                });
            }
        }
        let secret = self.secret.map(JudgeSecret::secret).ok_or_else(|| {
            EngineError::Precondition("this instance has no subject secret to judge with".into())
        })?;
        let audit_key = AuditKey::from(secret.audit_key());
        Ok(Outcome {
            finish: Finish {
                judgement: Some(evaluation.finish(None, &audit_key, secret.id(), &self.task.id)),
                copies: Some(copies),
                ..Finish::new(TaskState::Completed)
            },
            _running: running,
        })
    }

    /// A model a text still has to be screened with and this run's snapshot
    /// lacks. The subject and results are read only when the policy names a
    /// model that isn't here.
    pub(super) async fn missing_model(&self) -> Result<Option<String>, EngineError> {
        let policy = self.policy().await?;
        let mut models = policy.screens.models().into_iter();
        if models.all(|model| self.live.worker(model.as_str()).is_ok()) {
            return Ok(None);
        }
        let subject = self.subject().await?;
        self.screen_run().missing_model(&policy, &subject).await
    }

    /// The models that the next stage of `policy`'s screens still has to run.
    pub(super) async fn next_models(&self, policy: &Policy) -> Result<Vec<String>, EngineError> {
        let subject = self.subject().await?;
        self.screen_run().next_models(policy, &subject).await
    }

    fn screen_run(&self) -> ScreenRun<'a> {
        ScreenRun::new(
            self.store, self.live, self.task, self.fence, self.cancel, self.services,
        )
    }

    pub(super) async fn policy(&self) -> Result<Policy, EngineError> {
        let revision = self.task.revision.as_str();
        let bytes = self.store.revision(revision).await?.ok_or_else(|| {
            EngineError::Precondition(format!(
                "task `{}` runs the policy revision `{revision}`, which is not stored",
                self.task.id
            ))
        })?;
        // Serde's error is left out, as it can quote the policy.
        serde_json::from_slice(&bytes).map_err(|_| {
            let problem = format!("the policy revision `{revision}` can't be read");
            StorageError::Corrupt(problem).into()
        })
    }

    async fn subject(&self) -> Result<Subject, EngineError> {
        let stored = self.store.task_input(&self.task.id).await?;
        match stored.map(|stored| stored.input) {
            Some(TaskSpec::Subject(subject)) => Ok(subject),
            Some(TaskSpec::Input(_)) | None => Err(EngineError::Precondition(format!(
                "task `{}` has no stored subject",
                self.task.id
            ))),
        }
    }
}
