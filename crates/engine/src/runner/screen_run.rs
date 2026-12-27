use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_domain::cancel::CancelToken;
use apollo_domain::model::ModelName;
use apollo_domain::plan::{Plan, Stage, Step, StepName};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::Subject;
use apollo_domain::task::{StepResult, StepState, Task};
use apollo_domain::value::{Value, text_hash};
use apollo_domain::{ErrorKind, Label, TaskError};
use apollo_policy::{Policy, is_blank};
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::{Fence, StorageError};

use super::cache::ContentCache;
use super::plan_run::RunEnd;
use super::retry::Retry;
use super::run_services::RunServices;
use super::step::ClassifyStep;
use super::stop_if::StopIfGate;
use crate::error::EngineError;
use crate::ext::StepResultExt;
use crate::live::{LabelSource, LabelState, Live};
use crate::workers::ModelHandle;

/// The text screens of a judge task's policy over its subject's fields and
/// text parts, on `live`'s workers. Every result is written under `fence`.
pub(super) struct ScreenRun<'a> {
    store: &'a dyn Storage,
    live: &'a Live,
    task: &'a Task,
    fence: Fence<'a>,
    cancel: &'a CancelToken,
    services: &'a RunServices,
}

/// Why the screens didn't all finish.
#[derive(Debug)]
pub(super) enum ScreenStop {
    /// The run is over, and the task ends so.
    Ended(RunEnd),
    /// The store failed, or holds something that can't be read.
    Error(EngineError),
}

impl From<EngineError> for ScreenStop {
    fn from(error: EngineError) -> Self {
        Self::Error(error)
    }
}

impl From<StorageError> for ScreenStop {
    fn from(error: StorageError) -> Self {
        Self::Error(error.into())
    }
}

/// A field or part with text to screen, and its finished screens.
struct ScreenedText {
    unit: Unit,
    text: Arc<str>,
    content_hash: String,
    screens: BTreeMap<StepName, StepResult>,
}

/// What a model gave for one text, and the retries that took.
struct Screened {
    outcome: Result<Value, ScreenFailure>,
    retries: u32,
}

#[derive(Clone)]
struct ScreenFailure {
    error: TaskError,
    transient: bool,
}

impl From<EngineError> for ScreenFailure {
    fn from(error: EngineError) -> Self {
        Self {
            error: error.to_model_error(),
            transient: error.is_transient(),
        }
    }
}

impl ScreenedText {
    fn new(unit: Unit, text: &str) -> Self {
        Self {
            unit,
            text: Arc::from(text),
            content_hash: text_hash(text),
            screens: BTreeMap::new(),
        }
    }

    /// The texts of `subject` that aren't blank: the fields, then the parts,
    /// each in the request's order. A field's unit counts in the fields of
    /// `policy`, a part's in the subject's parts.
    fn all_of(subject: &Subject, policy: &Policy) -> Result<Vec<Self>, StorageError> {
        let mut texts = Vec::new();
        for field in &subject.fields {
            let index = policy.fields.iter().position(|name| *name == field.name);
            let index = index.ok_or_else(|| {
                StorageError::Corrupt("the subject has a field its policy lacks".into())
            })?;
            if !is_blank(&field.text) {
                texts.push(Self::new(Unit::Field(index as u32), &field.text));
            }
        }
        for (index, part) in subject.parts.iter().enumerate() {
            if let Some(text) = part.content.text().filter(|text| !is_blank(text)) {
                texts.push(Self::new(Unit::Part(index as u32), text));
            }
        }
        Ok(texts)
    }

    fn is_finished(&self, step: &Step) -> bool {
        self.screens.contains_key(&step.name)
    }

    /// Whether a done screen came from another revision of its model than
    /// `live` has. Without a revision nothing tells, so it counts as another.
    fn is_stale(&self, live: &Live) -> bool {
        let mut done = self
            .screens
            .values()
            .filter(|screen| screen.state == StepState::Done);
        done.any(|screen| {
            let now = live.workers.mr1(screen.model.as_str());
            now.is_none() || screen.mr1.as_deref() != now.as_deref()
        })
    }
}

impl<'a> ScreenRun<'a> {
    pub(super) fn new(
        store: &'a dyn Storage, live: &'a Live, task: &'a Task, fence: Fence<'a>,
        cancel: &'a CancelToken, services: &'a RunServices,
    ) -> Self {
        Self {
            store,
            live,
            task,
            fence,
            cancel,
            services,
        }
    }

    /// Runs the screens of `policy` stage by stage over the texts of
    /// `subject`, and gives every result, failed and skipped ones too. Blank
    /// texts and parts that stand for a task have none.
    ///
    /// The screens an earlier run finished are kept, unless one of a text's
    /// came from another revision of its model: then all of that text's are
    /// cleared and run again.
    ///
    /// A text that still fails after its retries has a failed result, and the
    /// others go on. A model this instance lacks, one whose labels aren't those
    /// of `policy`, a cancel and a lost claim end the run; what is written by
    /// then stays.
    pub(super) async fn run(
        &self, policy: &Policy, subject: &Subject,
    ) -> Result<Vec<StepResult>, ScreenStop> {
        self.unless_cancelled()?;
        let plan = &policy.screens;
        let mut texts = ScreenedText::all_of(subject, policy)?;
        self.resume(plan, &mut texts).await?;
        let cache = ContentCache::for_task(self.store, self.live, self.task, self.fence);
        for (index, stage) in plan.stages.iter().enumerate() {
            self.unless_cancelled()?;
            self.unless_missing(stage, &texts)?;
            for step in &stage.steps {
                self.screen(policy, step, &mut texts, cache.as_ref())
                    .await?;
            }
            self.gate(stage, &plan.stages[index + 1..], &mut texts)
                .await?;
        }
        Ok(texts
            .into_iter()
            .flat_map(|text| text.screens.into_values())
            .collect())
    }

    /// A model of `policy` that a text of `subject` still needs and this run's
    /// snapshot lacks. It writes nothing; the run would clear stale screens,
    /// so a text with one needs every model again.
    pub(super) async fn missing_model(
        &self, policy: &Policy, subject: &Subject,
    ) -> Result<Option<String>, EngineError> {
        let mut texts = ScreenedText::all_of(subject, policy)?;
        self.take_finished(&policy.screens, &mut texts).await?;
        let mut steps = policy.screens.steps();
        let missing = steps.find(|step| {
            self.live.worker(step.model.as_str()).is_err()
                && texts.iter().any(|text| !text.is_finished(step))
        });
        Ok(missing.map(|step| step.model.to_string()))
    }

    /// The models that the next stage of `policy`'s screens still has to run
    /// over the texts of `subject`; none when every screen is finished. It
    /// writes nothing, and counts a stale text as not screened, as
    /// [`ScreenRun::missing_model`] does.
    pub(super) async fn next_models(
        &self, policy: &Policy, subject: &Subject,
    ) -> Result<Vec<String>, EngineError> {
        let mut texts = ScreenedText::all_of(subject, policy)?;
        let plan = &policy.screens;
        self.take_finished(plan, &mut texts).await?;
        let next = texts
            .iter()
            .filter_map(|text| plan.next_stage(|name| text.screens.get(name)))
            .min();
        Ok(next
            .into_iter()
            .flat_map(|stage| &plan.stages[stage].steps)
            .filter(|step| texts.iter().any(|text| !text.is_finished(step)))
            .map(|step| step.model.to_string())
            .collect())
    }

    fn unless_cancelled(&self) -> Result<(), ScreenStop> {
        if self.cancel.is_cancelled() {
            return Err(ScreenStop::Ended(RunEnd::Cancelled));
        }
        Ok(())
    }

    /// Ends the run as failed when a text still needs a model of `stage` that
    /// this snapshot lacks.
    fn unless_missing(&self, stage: &Stage, texts: &[ScreenedText]) -> Result<(), ScreenStop> {
        for step in &stage.steps {
            if texts.iter().any(|text| !text.is_finished(step))
                && let Err(error) = self.live.worker(step.model.as_str())
            {
                return Err(ScreenStop::Ended(RunEnd::Failed(error.to_model_error())));
            }
        }
        Ok(())
    }

    /// Ends the run as failed when one of `labels`, those of `model` now,
    /// differs by id or name from what `policy` uses. Otherwise gives whether
    /// they fit, which can't be told while they aren't known.
    fn check_labels(
        &self, policy: &Policy, model: &ModelName, labels: Option<&[Label]>,
    ) -> Result<bool, ScreenStop> {
        if !policy.uses_labels_of(model) {
            return Ok(true);
        }
        let Some(labels) = labels else {
            return Ok(false);
        };
        let Some(changed) = policy.changed_label(model, labels) else {
            return Ok(true);
        };
        tracing::warn!(
            task = %self.task.id, %model, label = changed.pinned.id,
            pinned = %changed.pinned.name, present = changed.present,
            "a judge task fails: its model's labels changed since the request"
        );
        Err(Self::relabelled(model))
    }

    /// [`ScreenRun::check_labels`] before `model` is loaded for this run, with
    /// the labels of its weights in memory, else those the snapshot knows. The
    /// next load can read another commit of a model's repo than the snapshot
    /// did, so such labels that don't fit only count as not known.
    fn check_known_labels(&self, policy: &Policy, model: &ModelName) -> Result<bool, ScreenStop> {
        let worker = self.live.workers.get(model.as_str());
        let loaded = worker.filter(|worker| worker.snapshot().loaded);
        if let Some(labels) = loaded.and_then(|worker| worker.labels()) {
            return self.check_labels(policy, model, Some(&labels));
        }
        let Some(LabelState::Known(labels)) = self.live.labels.get(model.as_str()) else {
            return self.check_labels(policy, model, None);
        };
        let (_, config) = self.live.worker(model.as_str())?;
        if LabelSource::of(config) == LabelSource::Repo {
            return Ok(policy.changed_label(model, &labels).is_none());
        }
        self.check_labels(policy, model, Some(&labels))
    }

    /// [`ScreenRun::check_labels`] with the labels `handle` last loaded. Ends
    /// the run as failed too when they aren't usable.
    fn check_loaded_labels(
        &self, policy: &Policy, model: &ModelName, handle: &ModelHandle,
    ) -> Result<(), ScreenStop> {
        if self.check_labels(policy, model, handle.labels().as_deref())? {
            return Ok(());
        }
        tracing::warn!(
            task = %self.task.id, %model,
            "a judge task fails: its loaded model has no usable labels"
        );
        Err(Self::relabelled(model))
    }

    /// The caller reads this error, so it names none of the policy's labels.
    fn relabelled(model: &ModelName) -> ScreenStop {
        ScreenStop::Ended(RunEnd::Failed(TaskError::new(
            ErrorKind::ModelUnavailable,
            format!(
                "the labels of model `{model}` changed since the request; send a new request with a new request_id"
            ),
        )))
    }

    /// Takes over the screens an earlier run finished, and clears the stale
    /// ones: a finished slot is never written again.
    async fn resume(&self, plan: &Plan, texts: &mut [ScreenedText]) -> Result<(), ScreenStop> {
        let stale = self.take_finished(plan, texts).await?;
        if !stale.is_empty() {
            let cleared = self.store.clear_results(&self.task.id, self.fence, &stale);
            if !cleared.await? {
                return Err(ScreenStop::Ended(RunEnd::Lost));
            }
        }
        Ok(())
    }

    /// Gives `texts` their finished screens, and none to a text with a stale
    /// one: the units of those.
    async fn take_finished(
        &self, plan: &Plan, texts: &mut [ScreenedText],
    ) -> Result<Vec<Unit>, EngineError> {
        let mut stored: BTreeMap<Unit, Vec<(StepName, Update)>> = BTreeMap::new();
        for (Slot::Unit { unit, step }, update) in self.store.results(&self.task.id).await? {
            stored.entry(unit).or_default().push((step, update));
        }
        let mut stale = Vec::new();
        for text in texts {
            for (name, update) in stored.remove(&text.unit).unwrap_or_default() {
                if let Some(step) = plan.step(&name)
                    && update.state.is_finished()
                {
                    let screen = StepResult::from_stored(text.unit, step, update);
                    text.screens.insert(name, screen);
                }
            }
            if text.is_stale(self.live) {
                text.screens.clear();
                stale.push(text.unit);
            }
        }
        Ok(stale)
    }

    /// Runs `step` over every text without a result of it. The model gets at
    /// most one of its batches at a time, so a long subject doesn't fill its
    /// queue, and its `timeout` doesn't count the subject's own backlog.
    ///
    /// Ends the run as failed when the model's labels aren't those of `policy`.
    /// While they aren't known, nothing is taken from `cache`: only the model's
    /// load tells. A finished screen needs no check: the run that stored it
    /// made one.
    async fn screen(
        &self, policy: &Policy, step: &Step, texts: &mut [ScreenedText],
        cache: Option<&ContentCache<'_>>,
    ) -> Result<(), ScreenStop> {
        let label = step.model.as_str();
        let mut contents = Self::unscreened(step, texts);
        if contents.is_empty() {
            return Ok(());
        }
        let fits = self.check_known_labels(policy, &step.model)?;
        if let Some(cache) = cache.filter(|_| fits) {
            contents = self
                .take_cached(policy, step, texts, contents, cache)
                .await?;
        }
        let (_, model) = self.live.worker(label)?;
        let batch = model.max_concurrent.max(1) as usize;
        let mut chunks = contents.chunks(batch);
        while let Some(chunk) = chunks.next() {
            self.unless_cancelled()?;
            let read: Vec<Arc<str>> = chunk
                .iter()
                .map(|same| Arc::clone(&texts[same[0]].text))
                .collect();
            let (screened, unloaded) = self.classify(policy, step, &read).await?;
            let cancelled = self.cancel.is_cancelled();
            // A cancel that came before a failure wins: such a text is left
            // unfinished.
            let kept = || {
                let both = chunk.iter().zip(&screened);
                both.filter(|(_, screened)| screened.outcome.is_ok() || !cancelled)
            };
            let mut results: Vec<(usize, StepResult)> = kept()
                .flat_map(|(same, screened)| self.results(step, texts, same, screened))
                .collect();
            if let Some(failed) = unloaded.filter(|_| !cancelled) {
                // Each further chunk would only wait for the same load again.
                for same in chunks.by_ref().flatten() {
                    results.extend(self.results(step, texts, same, &failed));
                }
            }
            self.write(texts, results).await?;
            if let Some(cache) = cache {
                for (same, screened) in kept() {
                    if let Ok(value) = &screened.outcome {
                        let hash = &texts[same[0]].content_hash;
                        cache.store_text(label, hash, value).await;
                    }
                }
            }
        }
        self.unless_cancelled()
    }

    /// The indexes of the texts without a result of `step`, those with the
    /// same content together: they are classified once.
    fn unscreened(step: &Step, texts: &[ScreenedText]) -> Vec<Vec<usize>> {
        let mut places: BTreeMap<&str, usize> = BTreeMap::new();
        let mut contents: Vec<Vec<usize>> = Vec::new();
        for (index, text) in texts.iter().enumerate() {
            if text.is_finished(step) {
                continue;
            }
            let place = *places.entry(&text.content_hash).or_insert(contents.len());
            match contents.get_mut(place) {
                Some(same) => same.push(index),
                None => contents.push(vec![index]),
            }
        }
        contents
    }

    /// Stores the results of `step` that `cache` holds for `contents`, in one
    /// write, and gives the contents it doesn't hold. A value that names the
    /// labels of `policy` otherwise counts as not held: the key of a model
    /// without a fixed revision is the same for every commit of its repo.
    async fn take_cached(
        &self, policy: &Policy, step: &Step, texts: &mut [ScreenedText], contents: Vec<Vec<usize>>,
        cache: &ContentCache<'_>,
    ) -> Result<Vec<Vec<usize>>, ScreenStop> {
        let hash = |same: &Vec<usize>| texts[same[0]].content_hash.clone();
        let hashes: Vec<String> = contents.iter().map(hash).collect();
        let mut hits = cache.lookup_texts(step.model.as_str(), &hashes).await;
        hits.retain(|_, value| policy.agrees_with_names_in(&step.model, value));
        let mut results = Vec::new();
        let mut misses = Vec::new();
        for (same, hash) in contents.into_iter().zip(&hashes) {
            match hits.remove(hash) {
                Some(value) => {
                    let hit = Screened {
                        outcome: Ok(value),
                        retries: 0,
                    };
                    results.extend(self.results(step, texts, &same, &hit));
                }
                None => misses.push(same),
            }
        }
        let hits = results.len() as u64;
        self.write(texts, results).await?;
        self.services.cache_hits(hits);
        Ok(misses)
    }

    /// What the model of `step` gives for each of `texts`, at most one of its
    /// batches, and the failure of its load when it never loaded. The first
    /// try sends all texts together. A text the model fails on fails every
    /// text in its batch, so the failed ones are then sent one at a time,
    /// which counts as no retry. Transient failures left after that are tried
    /// again, one at a time too, within `[app].max_retries`.
    ///
    /// Ends the run as failed when the loaded model lacks a label `policy`
    /// uses, or doesn't say what its labels are. Each load is checked: a later
    /// one can read another commit of the model's repo.
    async fn classify(
        &self, policy: &Policy, step: &Step, texts: &[Arc<str>],
    ) -> Result<(Vec<Screened>, Option<Screened>), ScreenStop> {
        let label = step.model.as_str();
        let mut retry = Retry::new(self.live.config.app.max_retries, self.cancel);
        let mut screened: BTreeMap<usize, Screened> = BTreeMap::new();
        let mut open: Vec<usize> = (0..texts.len()).collect();
        let mut loaded = false;
        let mut together = texts.len() > 1;
        loop {
            let retries = retry.made();
            let sent_together = std::mem::take(&mut together);
            let mut unloaded = None;
            let outcomes: Vec<Result<Value, ScreenFailure>> =
                match self.services.load(self.live, label, self.cancel).await {
                    Ok((handle, shape, model)) => {
                        self.check_loaded_labels(policy, &step.model, &handle)?;
                        loaded = true;
                        let classify = ClassifyStep::new(label, model, &handle, shape, self.cancel);
                        let calls = open
                            .iter()
                            .map(|&index| classify.text(Arc::clone(&texts[index])));
                        let given = if sent_together {
                            futures::future::join_all(calls).await
                        } else {
                            let mut given = Vec::with_capacity(open.len());
                            for call in calls {
                                given.push(call.await);
                            }
                            given
                        };
                        // The worker loads again by itself after an idle unload
                        // or a panic, between the check above and the calls.
                        self.check_loaded_labels(policy, &step.model, &handle)?;
                        given
                            .into_iter()
                            .map(|outcome| outcome.map_err(ScreenFailure::from))
                            .collect()
                    }
                    Err(error) => {
                        let failure = ScreenFailure::from(error);
                        unloaded = (!loaded).then(|| Screened {
                            outcome: Err(failure.clone()),
                            retries,
                        });
                        vec![Err(failure); open.len()]
                    }
                };
            let mut again = Vec::new();
            let mut inference_failed = false;
            for (index, outcome) in open.into_iter().zip(outcomes) {
                if let Err(failure) = &outcome
                    && failure.transient
                {
                    again.push(index);
                    inference_failed |= failure.error.kind == ErrorKind::Inference;
                }
                screened.insert(index, Screened { outcome, retries });
            }
            open = again;
            if sent_together && inference_failed && !self.cancel.is_cancelled() {
                tracing::warn!(
                    task = %self.task.id, model = %label, texts = open.len(),
                    "screening texts together failed; running them one at a time"
                );
                continue;
            }
            if open.is_empty() || !retry.again(true).await {
                return Ok((screened.into_values().collect(), unloaded));
            }
            tracing::warn!(
                task = %self.task.id, model = %label, texts = open.len(), retry = retry.made(),
                "screening texts failed; running them again"
            );
        }
    }

    /// The finished results of `step` that `screened` gives the texts at
    /// `same`, which have one content.
    fn results(
        &self, step: &Step, texts: &[ScreenedText], same: &[usize], screened: &Screened,
    ) -> Vec<(usize, StepResult)> {
        let result = |&index: &usize| {
            let text = &texts[index];
            let mut result = StepResult::queued_for(text.unit, step);
            match &screened.outcome {
                Ok(value) => {
                    let hash = Some(text.content_hash.clone());
                    result.set_done(value.clone(), hash, true, self.live, self.task.profile);
                }
                Err(failure) => {
                    let mr1 = self.live.workers.mr1(step.model.as_str());
                    result.mr1 = mr1.as_deref().map(str::to_string);
                    result.state = StepState::Failed;
                    result.error = Some(failure.error.clone());
                }
            }
            result.retries = screened.retries;
            (index, result)
        };
        same.iter().map(result).collect()
    }

    /// Skips the steps of the `later` stages for each text on which a
    /// `stop_if` of `stage` fired.
    async fn gate(
        &self, stage: &Stage, later: &[Stage], texts: &mut [ScreenedText],
    ) -> Result<(), ScreenStop> {
        let mut skipped = Vec::new();
        for (index, text) in texts.iter().enumerate() {
            let Some(gate) = StopIfGate::of_stage(stage, |step| text.screens.get(step)) else {
                continue;
            };
            let steps = later.iter().flat_map(|stage| &stage.steps);
            let open = steps.filter(|step| !text.is_finished(step));
            let queued = open.map(|step| StepResult::queued_for(text.unit, step));
            skipped.extend(queued.map(|result| (index, gate.skipped(result))));
        }
        self.write(texts, skipped).await
    }

    /// Writes `results`, each with the index of its text, in one batch under
    /// the run's fence, and keeps them with their texts.
    async fn write(
        &self, texts: &mut [ScreenedText], results: Vec<(usize, StepResult)>,
    ) -> Result<(), ScreenStop> {
        if results.is_empty() {
            return Ok(());
        }
        let updates: Vec<(Slot, Update)> = results
            .iter()
            .map(|(_, result)| (result.slot(), Update::new(result, None)))
            .collect();
        let written = self
            .store
            .write_batch(&self.task.id, self.fence, &updates)
            .await?;
        if !written {
            return Err(ScreenStop::Ended(RunEnd::Lost));
        }
        for (index, result) in results {
            texts[index].screens.insert(result.step.clone(), result);
        }
        Ok(())
    }
}
