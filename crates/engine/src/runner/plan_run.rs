use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{ModelConfig, StrategyConfig};
use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::{Plan, Step, StepName, ValueRef};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{StepResult, StepState, Task};
use apollo_domain::value::{Classification, Value};
use apollo_domain::{ErrorKind, OutputKind, TaskError};
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::{Fence, StorageError};

use super::cache::{CacheWrite, ContentCache};
use super::part_run::{Fetched, PartRun};
use super::retry::Retry;
use super::run_services::RunServices;
use super::scan::{ScanCheckpoint, SegmentScan};
use super::step::{ClassifyStep, ReadStep};
use super::stop_if::StopIfGate;
use crate::error::EngineError;
use crate::ext::ModelConfigExt;
use crate::live::Live;
use crate::workers::{InputShape, ModelHandle};

/// How long to wait for a cold model to load. Separate from (and much longer
/// than) the model's `timeout`, which only starts once the weights are
/// resident.
pub(super) const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// One run of a task's compiled plan over part 0 of its input: the plan of
/// the task's stored revision, run stage by stage on `live`'s workers, the
/// steps of a stage at the same time. Every result is written under `fence`;
/// once a write finds the claim gone, the run stops without writing more.
pub(super) struct PlanRun<'a> {
    store: &'a dyn Storage,
    live: &'a Live,
    task: &'a Task,
    fence: Fence<'a>,
    cancel: &'a CancelToken,
    /// Where the server stages uploads.
    uploads: &'a Path,
    services: &'a RunServices,
}

/// How a run ended. The task itself is not finished here:
/// [`TaskRun::finish`](super::TaskRun::finish) does that.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RunEnd {
    /// Every stage ran, or the `stop_if` of step `stopped_by` skipped the
    /// later ones.
    Done {
        stopped_by: Option<StepName>,
    },
    /// A step failed: the stages after its own were not run, and their slots
    /// not written.
    Failed(TaskError),
    Cancelled,
    /// The task's deadline passed, which the error names.
    Expired(TaskError),
    /// A write found the run's claim gone: it wrote nothing.
    Lost,
}

impl<'a> PlanRun<'a> {
    pub(super) fn new(
        store: &'a dyn Storage, live: &'a Live, task: &'a Task, fence: Fence<'a>,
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
        }
    }

    /// Runs the plan's stages in order over part 0. Steps an earlier run
    /// finished are not run again: their stored results stand, and later
    /// steps read their values. A stage's steps are marked running in one
    /// write, run together, and their results written in one more. Once a
    /// stage has run, the first of its steps whose `stop_if` fires skips the
    /// steps of every later stage. A step that failed or was cancelled ends
    /// the run after its stage, with the later stages' slots unwritten.
    ///
    /// With the content cache on (the config's `[cache]`, and a profile that
    /// uses it), a step whose value is cached for what it reads is not run,
    /// and the values made are cached once their results are written. When
    /// every unfinished step resolves through the part's URL (the URL fast
    /// path, for plans without `stop_if`), their results are written in one
    /// batch and nothing is downloaded.
    ///
    /// A step whose store failed under it (a frame scan's checkpoint that
    /// can't be read) ends the run with that error, its stage's results
    /// unwritten, so the scheduler tries the run again.
    pub(super) async fn run(&self) -> Result<RunEnd, EngineError> {
        let plan = self.plan().await?;
        let task_id = self.task.id.as_str();
        let stored = self.store.task_input(task_id).await?;
        let input = stored
            .as_ref()
            .and_then(|stored| stored.input.as_input())
            .ok_or_else(|| {
                EngineError::Precondition(format!("task `{task_id}` has no stored input"))
            })?;
        let mut part = PartRun::new(
            task_id,
            Unit::Part(0),
            input,
            self.live,
            self.uploads,
            self.cancel,
            self.services,
        );
        part.resume(&plan, self.store.results(task_id).await?);
        let cache = ContentCache::for_part(self.store, self.live, self.task, self.fence, input);
        if let Some(cache) = &cache
            && let Some(end) = self.url_fast_path(&plan, &part, cache).await?
        {
            return Ok(end);
        }

        for (index, stage) in plan.stages.iter().enumerate() {
            if self.cancel.is_cancelled() {
                return Ok(RunEnd::Cancelled);
            }
            let todo: Vec<&Step> = stage
                .steps
                .iter()
                .filter(|step| !part.is_finished(&step.name))
                .collect();
            if !todo.is_empty() {
                let running: Vec<StepResult> = todo.iter().map(|step| part.running(step)).collect();
                if !self.write(&plan, &running).await? {
                    return Ok(RunEnd::Lost);
                }
                let (results, writes): (Vec<StepResult>, Vec<CacheWrite>) =
                    futures::future::join_all(
                        todo.iter()
                            .map(|step| self.run_step(&part, step, cache.as_ref())),
                    )
                    .await
                    .into_iter()
                    .collect::<Result<Vec<_>, EngineError>>()?
                    .into_iter()
                    .unzip();
                if !self.write(&plan, &results).await? {
                    return Ok(RunEnd::Lost);
                }
                // Cached only once their results are stored under the claim.
                if let Some(cache) = &cache {
                    for (result, write) in results.iter().zip(writes) {
                        cache.keep(result, write, part.used_fallback()).await;
                    }
                }
                for result in results {
                    part.record(result);
                }
            }
            if let Some(end) = part.stopped_in(stage) {
                return Ok(end);
            }
            if let Some(gate) = StopIfGate::of_stage(stage, |step| part.result(step)) {
                let skipped: Vec<StepResult> = plan.stages[index + 1..]
                    .iter()
                    .flat_map(|later| &later.steps)
                    .filter(|step| !part.is_finished(&step.name))
                    .map(|step| gate.skipped(part.queued(step)))
                    .collect();
                if !skipped.is_empty() && !self.write(&plan, &skipped).await? {
                    return Ok(RunEnd::Lost);
                }
                return Ok(RunEnd::Done {
                    stopped_by: Some(gate.by().clone()),
                });
            }
        }
        Ok(RunEnd::Done { stopped_by: None })
    }

    /// The URL fast path: when the content cache holds the value of every
    /// step not yet finished through the part's URL, their results are
    /// written in one batch and the run is done. `None` when it doesn't
    /// apply: a step's value isn't cached, the plan has a `stop_if`, or a
    /// stored failure or cancel ends the run anyway.
    async fn url_fast_path(
        &self, plan: &Plan, part: &PartRun<'_>, cache: &ContentCache<'_>,
    ) -> Result<Option<RunEnd>, EngineError> {
        if self.cancel.is_cancelled()
            || plan
                .stages
                .iter()
                .any(|stage| part.stopped_in(stage).is_some())
        {
            return Ok(None);
        }
        let Some(hits) = cache.by_url(plan, part).await else {
            return Ok(None);
        };
        let results: Vec<StepResult> = hits
            .into_iter()
            .filter_map(|hit| {
                let mut result = part.queued(plan.step(&hit.step)?);
                self.done(&mut result, hit.value, hit.content_hash, true);
                Some(result)
            })
            .collect();
        if results.is_empty() {
            return Ok(None);
        }
        if !self.write(plan, &results).await? {
            return Ok(Some(RunEnd::Lost));
        }
        self.services.cache_hits(results.len() as u64);
        tracing::debug!(task = %self.task.id, steps = results.len(), "url cache hit");
        Ok(Some(RunEnd::Done { stopped_by: None }))
    }

    /// The compiled plan stored under the task's revision.
    pub(super) async fn plan(&self) -> Result<Plan, EngineError> {
        let revision = self.task.revision.as_str();
        let bytes = self.store.revision(revision).await?.ok_or_else(|| {
            EngineError::Precondition(format!(
                "task `{}` runs the plan revision `{revision}`, which is not stored",
                self.task.id
            ))
        })?;
        serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Storage(StorageError::Corrupt(format!(
                "the plan revision `{revision}`: {e}"
            )))
        })
    }

    /// A model that a step of `plan` not finished yet needs and this run's
    /// snapshot lacks: the run would fail that step here, though an instance
    /// configured with it could run it. `None` when every such model is
    /// here. The stored results are read only when a model is missing.
    pub(super) async fn missing_model(&self, plan: &Plan) -> Result<Option<String>, EngineError> {
        let missing: Vec<&Step> = plan
            .steps()
            .filter(|step| self.worker(step.model.as_str()).is_err())
            .collect();
        if missing.is_empty() {
            return Ok(None);
        }
        let stored = self.store.results(&self.task.id).await?;
        let finished = |step: &Step| {
            stored.iter().any(|(slot, update)| {
                let Slot::Unit { unit, step: name } = slot;
                *unit == Unit::Part(0)
                    && name == &step.name
                    && update.state.is_finished()
                    && update.model == step.model
            })
        };
        Ok(missing
            .into_iter()
            .find(|step| !finished(step))
            .map(|step| step.model.to_string()))
    }

    /// Writes `results` in one batch under the run's fence; whether the
    /// claim still held.
    async fn write(&self, plan: &Plan, results: &[StepResult]) -> Result<bool, EngineError> {
        let updates: Vec<_> = results
            .iter()
            .map(|result| {
                let from_model = match &result.from {
                    ValueRef::Output(source) => plan.step(source).map(|step| step.model.clone()),
                    ValueRef::Input | ValueRef::InputAudio => None,
                };
                (result.slot(), Update::new(result, from_model))
            })
            .collect();
        Ok(self
            .store
            .write_batch(&self.task.id, self.fence, &updates)
            .await?)
    }

    /// `step`'s finished result: done with its value, failed with the error,
    /// or cancelled; and what the content cache keeps of it. A transient
    /// failure of its model is run again, within the `[app].max_retries`
    /// the part's fetch left; its retries are the fetch's and its own. An
    /// error when the store failed under the step: the step isn't finished.
    async fn run_step(
        &self, part: &PartRun<'_>, step: &Step, cache: Option<&ContentCache<'_>>,
    ) -> Result<(StepResult, CacheWrite), EngineError> {
        let label = step.model.as_str();
        let mut result = part.queued(step);
        result.mr1 = self.live.workers.mr1(label).as_deref().map(str::to_string);
        let mut retry: Option<Retry<'_>> = None;
        let error = loop {
            let error = match self.output(part, step, cache).await {
                Ok(StepOutput {
                    value,
                    content_hash,
                    complete,
                    write,
                }) => {
                    self.done(&mut result, value, content_hash, complete);
                    result.retries = self.retries(part, step, retry.as_ref());
                    return Ok((result, write));
                }
                Err(error) => error,
            };
            if matches!(&error, StepError::Engine(error) if StepError::is_store_failure(error)) {
                break error;
            }
            let retry = retry.get_or_insert_with(|| {
                Retry::new(self.live.config.app.max_retries, self.cancel)
                    .after(self.retries(part, step, None))
            });
            if error.is_cancel() || !retry.again(error.is_transient()).await {
                break error;
            }
            tracing::warn!(
                task = %self.task.id, step = %step.name, retry = retry.made(),
                "step failed; running it again"
            );
        };
        result.retries = self.retries(part, step, retry.as_ref());
        match error {
            error if error.is_cancel() => result.state = StepState::Cancelled,
            StepError::Engine(error) if StepError::is_store_failure(&error) => {
                return Err(error);
            }
            // A cancel that came before the failure wins: a load that failed
            // after it, or a wait for the next try that it ended, still ends
            // the step cancelled.
            _ if self.cancel.is_cancelled() => result.state = StepState::Cancelled,
            error => {
                result.state = StepState::Failed;
                result.error = Some(error.into_task_error());
            }
        }
        Ok((result, CacheWrite::Nothing))
    }

    /// The retries `step` took: its own (`retry`), or else those of the
    /// part's fetch when it reads the part's content.
    fn retries(&self, part: &PartRun<'_>, step: &Step, retry: Option<&Retry<'_>>) -> u32 {
        match retry {
            Some(retry) => retry.made(),
            None if step.from == ValueRef::Input || part.is_video() => part.fetch_retries(),
            None => 0,
        }
    }

    /// Sets `result` done with `value`: what fired, the model revision, the
    /// hash of what it read, and the basis of the task's profile.
    fn done(
        &self, result: &mut StepResult, value: Value, content_hash: Option<String>, complete: bool,
    ) {
        let label = result.model.as_str();
        if let Some(model) = self.live.config.models.get(label) {
            (result.triggered, result.low_quality) = model.report(&value);
        }
        result.mr1 = self.live.workers.mr1(label).as_deref().map(str::to_string);
        result.state = StepState::Done;
        result.value = Some(value);
        result.content_hash = content_hash;
        result.complete = complete;
        result.basis = self.task.profile.basis();
    }

    /// What `step` gives, with the hash of the content it read: the part's
    /// content, or the text an earlier step read off a still (none when
    /// blank, or read off a video). A value `cache` holds for that hash is
    /// taken without loading the model.
    async fn output(
        &self, part: &PartRun<'_>, step: &Step, cache: Option<&ContentCache<'_>>,
    ) -> Result<StepOutput, StepError> {
        let label = step.model.as_str();
        match &step.from {
            ValueRef::Input => {
                let fetched = part.fetched().await.map_err(StepError::Fetch)?;
                let content_hash = fetched.content_hash().map(str::to_string);
                if let (Some(cache), Some(hash)) = (cache, content_hash.as_deref())
                    && let Some(value) = cache.lookup(label, true, hash).await
                {
                    self.services.cache_hits(1);
                    return Ok(StepOutput::cached(value, content_hash));
                }
                let (handle, shape, model) = self.loaded(label).await?;
                let reads_text = model.architecture.output() == OutputKind::Text;
                // One copy of a database list for the whole step (every frame
                // of a scan), taken once the worker loaded with the config
                // that says whether its hashes are left for it.
                let list = self.services.run_list(model, label)?;
                let value = match fetched {
                    Fetched::Image { still, .. } if reads_text => {
                        ReadStep::new(label, model, &handle, self.cancel)
                            .image(still)
                            .await?
                    }
                    Fetched::Image { still, .. } => {
                        ClassifyStep::new(label, model, &handle, shape, self.cancel)
                            .keeping_every_score(self.task.profile.keeps_every_score())
                            .matching(list.as_ref())
                            .image(still)
                            .await?
                    }
                    Fetched::Text { text, .. } if !reads_text => {
                        ClassifyStep::new(label, model, &handle, shape, self.cancel)
                            .text(Arc::clone(text))
                            .await?
                    }
                    Fetched::Text { .. } => {
                        return Err(EngineError::Incompatible(format!(
                            "model '{label}' reads text in images; the input is text"
                        ))
                        .into());
                    }
                    Fetched::Video { video, .. } if reads_text => {
                        let strategy = self.strategy(label, model)?;
                        ReadStep::new(label, model, &handle, self.cancel)
                            .with_services(self.services)
                            .video(video, strategy)
                            .await?
                    }
                    Fetched::Video { video, .. } => {
                        let strategy = self.strategy(label, model)?;
                        let end = ClassifyStep::new(label, model, &handle, shape, self.cancel)
                            .with_services(self.services)
                            .keeping_every_score(self.task.profile.keeps_every_score())
                            .matching(list.as_ref())
                            .video(
                                video,
                                strategy,
                                self.checkpoint(part, step),
                                self.task.profile.early_exit(),
                            )
                            .await?;
                        // A scan that stopped early, or resumed from frames
                        // another instance may have made on other numerics,
                        // is not cached.
                        let write = if end.complete && !end.resumed {
                            CacheWrite::ValueAndHint
                        } else {
                            CacheWrite::Nothing
                        };
                        return Ok(StepOutput {
                            value: Value::Scan(end.scan),
                            content_hash,
                            complete: end.complete,
                            write,
                        });
                    }
                };
                Ok(StepOutput::whole(value, content_hash))
            }
            ValueRef::Output(source) => {
                let text = match part.result(source).and_then(|r| r.value.as_ref()) {
                    Some(Value::Text(text)) => text,
                    _ => {
                        return Err(EngineError::Incompatible(format!(
                            "step `{}` reads step `{source}`, which gave no text",
                            step.name
                        ))
                        .into());
                    }
                };
                let (handle, model) = self.worker(label)?;
                if model.architecture.output() == OutputKind::Text {
                    return Err(EngineError::Incompatible(format!(
                        "model '{label}' reads text in images; step `{source}` gives text"
                    ))
                    .into());
                }
                if part.is_video() {
                    let Fetched::Video { video, .. } =
                        part.fetched().await.map_err(StepError::Fetch)?
                    else {
                        return Err(EngineError::Incompatible(format!(
                            "step `{}` reads a video part that didn't open as a video",
                            step.name
                        ))
                        .into());
                    };
                    // The model loads only for a segment the cache misses.
                    let mut scan = SegmentScan::new(label, model, &handle, video, self.cancel)
                        .with_services(self.services);
                    if let Some(cache) = cache {
                        scan = scan.with_cache(cache);
                    }
                    return Ok(StepOutput::whole(Value::Scan(scan.run(text).await?), None));
                }
                // Blank text isn't classified, and its model isn't loaded.
                if text.text.trim().is_empty() {
                    return Ok(StepOutput::whole(
                        Value::Classification(Classification::default()),
                        None,
                    ));
                }
                let text_hash = text.content_hash();
                if let Some(cache) = cache
                    && let Some(value) = cache.lookup(label, false, &text_hash).await
                {
                    self.services.cache_hits(1);
                    return Ok(StepOutput::cached(value, Some(text_hash)));
                }
                let (handle, shape, model) = self.loaded(label).await?;
                let value = ClassifyStep::new(label, model, &handle, shape, self.cancel)
                    .text(Arc::from(text.text.as_str()))
                    .await?;
                Ok(StepOutput::whole(value, Some(text_hash)))
            }
            ValueRef::InputAudio => Err(EngineError::audio_unsupported().into()),
        }
    }

    /// Where `step`'s frame scan keeps its frames between runs, under the
    /// run's fence: none when its model has no `mr1`.
    fn checkpoint(&self, part: &PartRun<'_>, step: &Step) -> Option<ScanCheckpoint<'a>> {
        let mr1 = self.live.workers.mr1(step.model.as_str())?;
        Some(ScanCheckpoint::new(
            self.store,
            &self.task.id,
            part.queued(step).slot(),
            mr1,
            self.fence,
        ))
    }

    /// The video strategy `model` scans with.
    fn strategy(
        &self, label: &str, model: &ModelConfig,
    ) -> Result<&'a StrategyConfig, EngineError> {
        let name = model.video_strategy.as_deref().ok_or_else(|| {
            EngineError::Config(format!(
                "model '{label}' reads a video but sets no video_strategy"
            ))
        })?;
        self.live
            .config
            .strategies
            .get(name)
            .ok_or_else(|| EngineError::Config(format!("unknown strategy '{name}'")))
    }

    /// `label`'s worker once its weights are loaded (and the repo labels the
    /// load read are published, see [`RunServices::loaded`]), its input
    /// shape, and its config in this run's snapshot. A cold model may load
    /// for up to [`MODEL_LOAD_TIMEOUT`] before its own `timeout` starts.
    async fn loaded(
        &self, label: &str,
    ) -> Result<(Arc<ModelHandle>, InputShape, &'a ModelConfig), EngineError> {
        let (handle, model) = self.worker(label)?;
        match tokio::time::timeout(MODEL_LOAD_TIMEOUT, handle.ensure_loaded(self.cancel)).await {
            Ok(shape) => {
                let shape = shape?;
                self.services.loaded(model, &handle).await;
                Ok((handle, shape, model))
            }
            Err(_) => Err(EngineError::load_timed_out(label, MODEL_LOAD_TIMEOUT)),
        }
    }

    /// `label`'s worker, not yet loaded, and its config in this run's
    /// snapshot.
    fn worker(&self, label: &str) -> Result<(Arc<ModelHandle>, &'a ModelConfig), EngineError> {
        match (
            self.live.workers.get(label),
            self.live.config.models.get(label),
        ) {
            (Some(handle), Some(model)) => Ok((handle, model)),
            _ => Err(EngineError::UnknownModel(label.to_string())),
        }
    }
}

/// What a step gave: its value, the hash of what it read, whether it ran
/// to its end (false only for a scan that stopped early), and what the
/// content cache keeps of it.
struct StepOutput {
    value: Value,
    content_hash: Option<String>,
    complete: bool,
    write: CacheWrite,
}

impl StepOutput {
    /// A value of a step that ran to its end.
    fn whole(value: Value, content_hash: Option<String>) -> Self {
        Self {
            value,
            content_hash,
            complete: true,
            write: CacheWrite::ValueAndHint,
        }
    }

    /// A value the cache held for what the step read. Only complete values
    /// are cached.
    fn cached(value: Value, content_hash: Option<String>) -> Self {
        Self {
            value,
            content_hash,
            complete: true,
            write: CacheWrite::HintOnly,
        }
    }
}

/// Why a step gave no value: its part's content couldn't be fetched, or its
/// model failed.
enum StepError {
    Fetch(TaskError),
    Engine(EngineError),
}

impl StepError {
    /// Whether the run's cancel stopped the step, in its fetch or its model.
    fn is_cancel(&self) -> bool {
        match self {
            Self::Fetch(error) => error.kind == ErrorKind::Cancelled,
            Self::Engine(error) => matches!(error, EngineError::Cancelled),
        }
    }

    /// Whether `error` is the store failing under a step, which a later try
    /// of the run may not meet: not a corrupt record, which reads the same
    /// on every try.
    fn is_store_failure(error: &EngineError) -> bool {
        matches!(
            error,
            EngineError::Storage(error) if !matches!(
                error,
                StorageError::Corrupt(_) | StorageError::NoSuchList(_) | StorageError::Invalid(_)
            )
        )
    }

    /// Whether running the step again could succeed. A fetch's transient
    /// failures were fetched again already, and a corrupt record reads the
    /// same on every try.
    fn is_transient(&self) -> bool {
        match self {
            Self::Fetch(_) | Self::Engine(EngineError::Storage(StorageError::Corrupt(_))) => false,
            Self::Engine(error) => error.is_transient(),
        }
    }

    fn into_task_error(self) -> TaskError {
        match self {
            Self::Fetch(error) => error,
            Self::Engine(error) => error.to_model_error(),
        }
    }
}

impl From<EngineError> for StepError {
    fn from(error: EngineError) -> Self {
        Self::Engine(error)
    }
}
