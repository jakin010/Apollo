use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use apollo_config::ConfigError;
use apollo_domain::judgement::Judgement;
use apollo_domain::model::ModelLabels;
use apollo_domain::plan::PlanChoice;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::subject::{JudgeName, PartContent, Subject, SubjectPart};
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{Input, MediaKind, Url};
use apollo_engine::lifecycle::Engine;
use apollo_engine::submit::{ClassifySubmission, Content, JudgeSubmission};
use apollo_engine::tasks::TaskView;
use apollo_engine::{JudgeState, JudgeStatus, OwnerScope};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::dto::{LineContent, PartLine, SubjectLine};
use super::{Measure, TryConfig, TryReport};
use crate::ext::TaskExt;

/// How long the judge may take to be ready once its models' labels are known:
/// only the scratch database is still asked.
const READY_WITHIN: Duration = Duration::from_secs(30);

/// Longer than any task of a run: a judge's has its deadline.
const TASK_WITHIN: Duration = Duration::from_secs(24 * 3600);

/// The in-process engine that judges the subjects. Clones share it.
#[derive(Clone)]
pub(super) struct TryRun {
    engine: Engine,
    judge: JudgeName,
    /// The most subjects in flight.
    max_queued: usize,
}

impl TryRun {
    pub(super) fn new(engine: Engine, judge: JudgeName, max_queued: usize) -> Self {
        Self {
            engine,
            judge,
            max_queued,
        }
    }

    /// Starts the engine of `config`, its judge ready.
    pub(super) async fn start(config: TryConfig, secret: SubjectSecret) -> anyhow::Result<Self> {
        let TryConfig {
            config,
            judge,
            policy: _,
            max_queued,
        } = config;
        let storage = apollo_storage::store::open(&config.database)
            .await
            .context("opening the database of the try run")?;
        let engine = Engine::for_command(Arc::new(config), storage, Some(secret))?;
        let run = Self::new(engine, judge, max_queued);
        if let Err(error) = run.ready().await {
            run.end().await;
            return Err(error);
        }
        Ok(run)
    }

    /// Returns once the judge takes work. Loads the models whose labels the
    /// policy waits for: their repo may not be reached otherwise.
    pub(super) async fn ready(&self) -> anyhow::Result<()> {
        if self.status()?.policy_revision.is_none() {
            for model in self.engine.config().models.keys() {
                if self.engine.model_labels(model) == Some(ModelLabels::LabelsPending) {
                    eprintln!("loading {model}…");
                    self.engine
                        .load_model(model)
                        .await
                        .with_context(|| format!("loading model `{model}` for its labels"))?;
                }
            }
        }
        let deadline = Instant::now() + READY_WITHIN;
        loop {
            let status = self.status()?;
            let JudgeState::Unavailable(reason) = status.state else {
                return Ok(());
            };
            if status.policy_revision.is_none() {
                return Err(ConfigError::Policy(reason).into());
            }
            if Instant::now() >= deadline {
                bail!("judge `{}` is unavailable: {reason}", self.judge);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn status(&self) -> anyhow::Result<JudgeStatus> {
        let judges = self.engine.status().judges;
        judges
            .into_iter()
            .find(|judge| judge.name == self.judge.as_str())
            .with_context(|| format!("the engine has no judge `{}`", self.judge))
    }

    /// Judges `subjects`, some at the same time, and writes what came of each
    /// to `out` in their order, adding it to `measure`. Returns how many weren't
    /// judged.
    pub(super) async fn judge_all(
        &self, subjects: Vec<SubjectLine>, measure: &mut Measure, out: &mut impl Write,
    ) -> anyhow::Result<usize> {
        // In the file's order, until written.
        let mut unwritten: VecDeque<usize> = subjects.iter().map(|s| s.number).collect();
        let mut subjects = subjects.into_iter();
        let mut running = JoinSet::new();
        let mut ended = BTreeMap::new();
        let mut failed = 0;
        loop {
            while running.len() < self.max_queued
                && let Some(subject) = subjects.next()
            {
                let run = self.clone();
                running.spawn(async move { (subject.number, run.judge(subject).await) });
            }
            let Some(judged) = running.join_next().await else {
                return Ok(failed);
            };
            let (number, outcome) = judged.context("judging a subject")?;
            ended.insert(number, outcome);
            while let Some(&line) = unwritten.front()
                && let Some(outcome) = ended.remove(&line)
            {
                unwritten.pop_front();
                failed += usize::from(outcome.is_err());
                let report = TryReport { line, outcome };
                write!(out, "{report}")?;
                measure.add(&report);
            }
        }
    }

    /// The judgement of `subject`, once its media is classified, or why there
    /// is none.
    async fn judge(&self, subject: SubjectLine) -> Result<Judgement, String> {
        let SubjectLine {
            number: _,
            subject_key,
            fields,
            parts,
            attributes,
            request_id,
            expected: _,
        } = subject;
        let subject = Subject {
            fields,
            parts: self.with_sources(parts).await?,
            attributes,
        };
        let submission = JudgeSubmission {
            judge: self.judge.clone(),
            subject_key,
            subject,
            metadata: BTreeMap::new(),
            passthrough: BTreeMap::new(),
            request_id,
            deadline_seconds: None,
        };
        let submitted = self.engine.judge(submission, None, &OwnerScope::All).await;
        let id = submitted.map_err(|e| e.to_string())?.id;
        self.ended(&id).await?;
        let read = self.engine.get(&id, TaskView::Default).await;
        let read = read.map_err(|e| e.to_string())?;
        read.ok_or("the judge task disappeared")?.task.judged()
    }

    /// `parts` as a Judge request has them, each media file classified. A file
    /// that couldn't be is still a source: the policy says what that means.
    async fn with_sources(&self, parts: Vec<PartLine>) -> Result<Vec<SubjectPart>, String> {
        let mut classified = Vec::new();
        let mut sourced = Vec::with_capacity(parts.len());
        for (index, part) in parts.into_iter().enumerate() {
            let PartLine {
                id,
                role,
                parent,
                created_at,
                content,
            } = part;
            let content = match content {
                LineContent::Text(text) => PartContent::Text(text),
                LineContent::Media { path, kind } => {
                    let url = Url {
                        main: path.to_string_lossy().into_owned(),
                        fallback: None,
                    };
                    let task = self.classify(url, kind).await;
                    let task = task.map_err(|e| format!("parts[{index}] (`{id}`): {e}"))?;
                    classified.push(task.clone());
                    PartContent::Source(task)
                }
            };
            sourced.push(SubjectPart {
                id,
                role,
                parent,
                created_at,
                content,
            });
        }
        for task in classified {
            self.ended(&task).await?;
        }
        Ok(sourced)
    }

    /// Submits the media at `url` for the plan of its kind; the task's id.
    async fn classify(&self, url: Url, kind: MediaKind) -> Result<String, String> {
        let input = match kind {
            MediaKind::Image => Input::Image(url),
            MediaKind::Video => Input::Video(url),
            MediaKind::Audio | MediaKind::Text => return Err("not an image or a video".into()),
        };
        let submission = ClassifySubmission {
            plan: PlanChoice::Named(kind.modality().as_str().to_string()),
            content: Content::Input(input),
            profile: RunProfile::Normal,
            class: WorkClass::Bulk,
            request_id: None,
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        let submitted = self.engine.classify(submission, None).await;
        submitted.map(|task| task.id).map_err(|e| e.to_string())
    }

    /// Returns once the task `id` has ended, however it did.
    async fn ended(&self, id: &str) -> Result<(), String> {
        match self.engine.wait_for(id, TASK_WITHIN).await {
            Ok(Some(task)) if task.state.is_terminal() => Ok(()),
            Ok(Some(_)) => Err("a task of the subject didn't end".into()),
            Ok(None) => Err("a task of the subject disappeared".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Stops the engine and lets go of its database.
    pub(super) async fn end(self) {
        self.engine.hand_back().await;
    }
}
