//! Per-task dispatch: fetch + decode each input once, fan out to model workers,
//! and gate total in-flight work via the global semaphore.
//!
//! Resume-aware throughout: a model already `Done` from a previous run is skipped,
//! and an interrupted video scan continues from its persisted frame checkpoint.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_config::{Aggregation, ModelConfig, SamplingKind, StrategyConfig, TriggerConfig};
use apollo_domain::{
    Classification, DecodedImage, Input, Item, ItemState, MediaKind, Modality, ModelOutput,
    ModelResult, ModelState, OutputKind, Sample, TaskError, TextOutput, Url,
};
use apollo_media::{
    Confirm, FrameRef, FrameRequest, LocalMedia, MediaError, VideoInfo, VideoShare,
};

use apollo_storage::Delivery;

use crate::Engine;
use crate::aggregate;
use crate::error::EngineError;
use crate::gate::GatePermit;
use crate::worker::{InputShape, ModelHandle};

/// How long to wait for a cold model to download and load. Separate from (and
/// much longer than) the per-classification `timeout`, which only starts once
/// the weights are resident.
const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// A fetched, decoded/probed input ready for inference.
enum Fetched {
    Image(StillImage),
    Video {
        /// Owns the file `share` reads: a download is deleted when dropped.
        _media: LocalMedia,
        info: VideoInfo,
        /// Probes and decoded frames, shared by every model scanning this video
        /// (and by retries), so each is done once.
        share: Arc<VideoShare>,
    },
    Text(Arc<str>),
}

/// A decoded still image, and copies of it resized to the models' input
/// sizes. Each size is resized once, on the blocking pool, and shared by every
/// model of the item that takes it (and by later pipeline steps), so a model's
/// worker thread gets its input ready to batch instead of resizing a
/// full-resolution photo while the GPU waits.
struct StillImage {
    /// Shared so each model that needs the full image classifies the same
    /// buffer, uncopied.
    full: Arc<DecodedImage>,
    resized: Mutex<HashMap<u32, Arc<tokio::sync::OnceCell<Arc<DecodedImage>>>>>,
}

impl StillImage {
    fn new(full: DecodedImage) -> Self {
        Self {
            full: Arc::new(full),
            resized: Mutex::new(HashMap::new()),
        }
    }

    /// The image as a model with `shape` takes it.
    async fn input_for(&self, shape: InputShape) -> Result<Arc<DecodedImage>, EngineError> {
        let size = shape.size;
        if !shape.resize_ahead || (self.full.width == size && self.full.height == size) {
            return Ok(Arc::clone(&self.full));
        }
        let cell = Arc::clone(
            self.resized
                .lock()
                .expect("resized lock poisoned")
                .entry(size)
                .or_default(),
        );
        let resized = cell
            .get_or_try_init(|| async {
                let full = Arc::clone(&self.full);
                let img = tokio::task::spawn_blocking(move || {
                    apollo_inference::resize_to_input(&full, size)
                })
                .await
                .map_err(|e| EngineError::Join(e.to_string()))?
                .map_err(|e| EngineError::Inference(e.to_string()))?;
                Ok::<_, EngineError>(Arc::new(img))
            })
            .await?;
        Ok(Arc::clone(resized))
    }
}

/// What every model of an item's parallel set (or pipeline step) shares.
struct ModelRun<'a> {
    task_id: &'a str,
    idx: usize,
    item: &'a Item,
    fetched: &'a Fetched,
    content_hash: Option<&'a str>,
    url_hash: Option<&'a str>,
    fresh_after: i64,
    cancel: &'a AtomicBool,
    /// For a pipeline step with an `input`: the text that step's model read,
    /// which the models classify instead of the item's input.
    text_input: Option<&'a TextOutput>,
}

/// How one model of a parallel set ended.
enum SetOutcome {
    /// Done (or served from cache); already persisted.
    Finished(ModelResult),
    /// Failed; already persisted. `transient` failures may be retried.
    Failed {
        result: ModelResult,
        transient: bool,
    },
    /// Its result could not be stored. Retried like a transient failure; the
    /// item never finishes as if the result were stored.
    Unstored(TaskError),
    /// The task was cancelled mid-run.
    Cancelled,
}

/// Frames extracted per ffmpeg batch. The next batch is extracted while the
/// current one is classified.
const EXTRACT_CHUNK: usize = 32;

/// Frames extracted per ffmpeg batch for a model that reads text: they are
/// near full size (~3 MB each), and each takes seconds to read, so a few at a
/// time is enough.
const READ_CHUNK: usize = 8;

/// One model's frame scan over a fetched video.
#[derive(Clone, Copy)]
struct FrameScanRun<'a> {
    task_id: &'a str,
    idx: usize,
    label: &'a str,
    handle: &'a ModelHandle,
    /// The video, with the probes and frames other scans of it share.
    share: &'a Arc<VideoShare>,
    info: &'a VideoInfo,
    /// The model's square input side; frames are extracted at this size.
    input_size: u32,
    /// Per-frame classification deadline.
    timeout: Duration,
    cancel: &'a AtomicBool,
    /// For a `pdq` model with a database list: the copy of the list taken
    /// for this scan segment, with the model's config of that run, which
    /// every frame it classifies is matched against.
    blocklist: Option<&'a crate::blocklist::RunList>,
}

/// A frame chunk being extracted in the background. Dropping it (early exit,
/// cancellation, error) aborts the extraction, which kills its ffmpeg process.
struct Prefetch(tokio::task::JoinHandle<Result<Vec<Arc<DecodedImage>>, apollo_media::MediaError>>);

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A background task, aborted when dropped (on an early return, say).
struct Background<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Background<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The result of fetching an item's input once.
struct FetchedInput {
    fetched: Fetched,
    /// BLAKE3 of the content (lowercase hex), when it could be hashed.
    content_hash: Option<String>,
    /// Whether the content came from the `fallback` URL rather than `main`.
    used_fallback: bool,
}

impl Engine {
    /// Process one item: skip if already terminal, fetch the input once, run every
    /// requested model (resumed models skipped), then mark the item terminal and
    /// fire its webhook. Owns `self` so it can be spawned per item.
    pub(crate) async fn run_item(
        self, task_id: String, idx: usize, mut item: Item, cancel: Arc<AtomicBool>,
        reservation: crate::Reservation,
    ) {
        // Release the admission reservation on every exit path.
        let _reservation = reservation;

        // recover() already re-fired webhooks for terminal items.
        if aggregate::item_terminal(item.state) {
            return;
        }
        // Cancelled before this item started: mark it and stop.
        if cancel.load(Ordering::SeqCst) {
            self.cancel_item(&task_id, idx).await;
            return;
        }
        // Resumed item whose models all finished but never got marked complete
        // (crash between the last result and the item transition): finalize without
        // re-fetching or re-running anything.
        if !item.models.is_empty() && item.models.iter().all(|m| model_done(&item, m)) {
            self.complete_item(&task_id, idx).await;
            return;
        }

        // Content cache — URL fast path: when every still-pending model resolves
        // through the url->content-hash->result chain, persist those results and
        // finish without fetching or running anything (bounded by the cache TTL).
        // Skipped for pipeline items: the URL fast path resolves every model from
        // cache at once, which would bypass the per-step gate (a step the gate
        // should skip could be resurrected from another task's content cache).
        // Pipelines consult the content cache per step, after the gate decision.
        if self.cache_enabled()
            && item.pipeline.is_none()
            && let Some(url) = item_url(&item.input)
            && self.try_url_cache(&task_id, idx, &item, url).await
        {
            self.complete_item(&task_id, idx).await;
            return;
        }

        // Bound concurrent items globally (a coarse VRAM/throughput cap; the real
        // GPU batching happens inside each model worker). Admission is by priority:
        // an item's priority is the highest among the models it targets, so a
        // high-priority item is admitted ahead of earlier-queued lower-priority ones.
        // The slot is held while fetching and running models, and released while
        // backing off between retries.
        let priority = self.item_priority(&item);
        // Waiting for a slot can take a while: a cancel meanwhile ends the wait,
        // so the item stops counting toward the admission limits at once.
        let Some(granted) = self.slot_or_cancel(priority, &cancel).await else {
            self.cancel_item(&task_id, idx).await;
            return;
        };
        let mut permit = Some(granted);

        match self
            .inner
            .storage
            // Not a finish: no delivery to record.
            .set_item_state(
                &task_id,
                idx,
                ItemState::Processing,
                None,
                self.fence(),
                Delivery::Off,
            )
            .await
        {
            Ok(true) => {}
            // It finished meanwhile: another runner (an instance that took
            // the task over) ran it.
            Ok(false) => {
                tracing::info!(task = %task_id, item = idx, "item already finished; not running it");
                return;
            }
            Err(e) => {
                tracing::error!(task = %task_id, item = idx, error = %e, "set item processing");
            }
        }
        self.notify_item_change(&task_id, idx).await;

        tracing::debug!(task = %task_id, item = idx, models = item.models.len(), "processing item");
        // Fetch with retries: a transient failure (e.g. an unreachable host) puts
        // the item into `Retrying` and tries again, up to `[app].max_retries`. A
        // permanent one (refused URL, undecodable content) fails at once.
        let max_retries = self.config().app.max_retries;
        let FetchedInput {
            fetched,
            content_hash,
            used_fallback,
        } = loop {
            let fetched = self
                .fetch_item(&item.input, item.content_hash.as_deref(), &cancel)
                .await;
            if cancel.load(Ordering::SeqCst) {
                self.cancel_item(&task_id, idx).await;
                return;
            }
            if let Err(e) = &fetched {
                self.inner.metrics.fetch_failed(e.is_transient());
            }
            match fetched {
                Ok(f) => break f,
                Err(e) if e.is_transient() && item.retries < max_retries => {
                    let err = e.to_fetch_error();
                    if !self
                        .retry_after_failure(
                            &task_id, idx, &mut item, err, &mut permit, priority, &cancel,
                        )
                        .await
                    {
                        return;
                    }
                }
                Err(e) => {
                    // Permanent, or retries exhausted: dead-lettered failure.
                    self.fail_item(&task_id, idx, &item, e.to_fetch_error())
                        .await;
                    return;
                }
            }
        };

        // Reported with the task; its webhooks carry it from the next event on.
        // An upload hashed while it was staged has it stored already.
        if let Some(ch) = &content_hash
            && item.content_hash.as_ref() != Some(ch)
        {
            match self
                .inner
                .storage
                .set_item_content_hash(&task_id, idx, ch, self.fence())
                .await
            {
                Ok(true) => item.content_hash = Some(ch.clone()),
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(task = %task_id, item = idx, error = %e, "store content hash");
                }
            }
        }
        // The cache is keyed by the content hash, only when it is enabled, and
        // only by a hash stored with the item: a delete of the task finds the
        // content's cache entries by it.
        let content_hash = content_hash
            .filter(|ch| self.cache_enabled() && item.content_hash.as_ref() == Some(ch));

        let fresh_after = self.cache_fresh_after();
        // The url->content hint is keyed by `main`, so only record it when the
        // bytes actually came from `main` (not from the fallback).
        let url_hash = if used_fallback || content_hash.is_none() {
            None
        } else {
            // Not for a local file: another host's file at that path, or the
            // same path rewritten, is other bytes.
            item_url(&item.input)
                .filter(|u| !apollo_media::fetch::is_local_source(&u.main))
                .map(|u| blake3_hex(u.main.as_bytes()))
        };

        // Pipeline items run as an ordered, gated sequence with strict failure
        // semantics; the input was fetched once above and is reused per step.
        if let Some(name) = item.pipeline.clone() {
            self.run_pipeline(
                &task_id,
                idx,
                item,
                &name,
                &fetched,
                content_hash.as_deref(),
                url_hash.as_deref(),
                fresh_after,
                &cancel,
                &mut permit,
                priority,
            )
            .await;
            return;
        }

        // Parallel set: the models run concurrently (each has its own worker
        // thread, and a video scan's frame extraction overlaps the others'
        // inference); a model failure does not sink its siblings. Models that
        // failed transiently are retried (only those — finished models are kept)
        // up to `[app].max_retries`; after that the item completes with the
        // per-model errors. A result that still can't be stored then fails the
        // item, which stores the error for that model.
        let mut permanent_failures: HashSet<String> = HashSet::new();
        let unstored = loop {
            if cancel.load(Ordering::SeqCst) {
                self.cancel_item(&task_id, idx).await;
                return;
            }
            let todo: Vec<String> = item
                .models
                .iter()
                .filter(|label| !model_done(&item, label) && !permanent_failures.contains(*label))
                .cloned()
                .collect();
            let ctx = ModelRun {
                task_id: &task_id,
                idx,
                item: &item,
                fetched: &fetched,
                content_hash: content_hash.as_deref(),
                url_hash: url_hash.as_deref(),
                fresh_after,
                cancel: &cancel,
                text_input: None,
            };
            let outcomes =
                futures::future::join_all(todo.iter().map(|label| self.run_set_model(&ctx, label)))
                    .await;

            let mut retryable: Option<TaskError> = None;
            let mut unstored: Option<TaskError> = None;
            let mut cancelled = false;
            for (label, outcome) in todo.into_iter().zip(outcomes) {
                match outcome {
                    SetOutcome::Finished(result) => {
                        item.results.insert(label, result);
                    }
                    SetOutcome::Failed { result, transient } => {
                        if transient {
                            retryable = result.error.clone();
                        } else {
                            permanent_failures.insert(label.clone());
                        }
                        item.results.insert(label, result);
                    }
                    SetOutcome::Unstored(err) => {
                        // What a previous attempt left in memory isn't stored.
                        item.results.remove(&label);
                        retryable = Some(err.clone());
                        unstored = Some(err);
                    }
                    SetOutcome::Cancelled => cancelled = true,
                }
            }
            if cancelled {
                self.cancel_item(&task_id, idx).await;
                return;
            }

            match retryable {
                Some(err) if item.retries < max_retries => {
                    if !self
                        .retry_after_failure(
                            &task_id, idx, &mut item, err, &mut permit, priority, &cancel,
                        )
                        .await
                    {
                        return;
                    }
                }
                _ => break unstored,
            }
        };

        match unstored {
            Some(err) => self.fail_item(&task_id, idx, &item, err).await,
            None => self.complete_item(&task_id, idx).await,
        }
    }

    /// Record a failed attempt that will be retried: bump and persist the retry
    /// count, mark the item `Retrying` (keeping the error for diagnostics; the
    /// wire still reports the task as processing), notify, and back off. The
    /// concurrency slot is released during the backoff so a retrying item never
    /// blocks other work. Returns `false` if the task was cancelled meanwhile (the
    /// item is then already marked cancelled), or the item finished elsewhere.
    #[allow(clippy::too_many_arguments)]
    async fn retry_after_failure(
        &self, task_id: &str, idx: usize, item: &mut Item, err: TaskError,
        permit: &mut Option<GatePermit>, priority: i32, cancel: &AtomicBool,
    ) -> bool {
        let max = self.config().app.max_retries;
        item.retries += 1;
        if let Err(e) = self
            .inner
            .storage
            .set_item_retries(task_id, idx, item.retries, self.fence())
            .await
        {
            tracing::warn!(
                task = %task_id, item = idx, retries = item.retries, error = %e,
                "could not store the item's retry count"
            );
        }
        if let Ok(false) = self
            .inner
            .storage
            // Not a finish: no delivery to record.
            .set_item_state(
                task_id,
                idx,
                ItemState::Retrying,
                Some(&err),
                self.fence(),
                Delivery::Off,
            )
            .await
        {
            return false;
        }
        tracing::warn!(
            task = %task_id, item = idx, attempt = item.retries, max,
            error = %err.message, "item attempt failed; will retry"
        );
        self.notify_item_change(task_id, idx).await;

        permit.take();
        // A cancel during the backoff or the wait for a slot ends it at once,
        // so the item stops counting toward the admission limits.
        if self
            .sleep_or_cancel(retry_backoff(item.retries), cancel)
            .await
        {
            self.cancel_item(task_id, idx).await;
            return false;
        }
        match self.slot_or_cancel(priority, cancel).await {
            Some(granted) => *permit = Some(granted),
            None => {
                self.cancel_item(task_id, idx).await;
                return false;
            }
        }
        !matches!(
            self.inner
                .storage
                // Not a finish: no delivery to record.
                .set_item_state(
                    task_id,
                    idx,
                    ItemState::Processing,
                    None,
                    self.fence(),
                    Delivery::Off
                )
                .await,
            Ok(false)
        )
    }

    /// Run one model of a parallel set or pipeline step: content-cache fast
    /// path, else run it, cache its output, and persist the result. Runs
    /// concurrently with the set's (or step's) other models.
    async fn run_set_model(&self, ctx: &ModelRun<'_>, label: &str) -> SetOutcome {
        let (task_id, idx) = (ctx.task_id, ctx.idx);

        // A model classifying text read in an earlier step is cached by that
        // text (the same text gives the same result, whatever it was read
        // from), and has no url hint: its result is not the item's. Text with
        // nothing in it is not cached: it is not classified at all.
        let text_hash = ctx
            .text_input
            .filter(|text| ctx.content_hash.is_some() && has_text(text, ctx.fetched))
            .map(|text| text_input_hash(text, ctx.fetched));
        let (content_hash, url_hash) = match ctx.text_input {
            Some(_) => (text_hash.as_deref(), None),
            None => (ctx.content_hash, ctx.url_hash),
        };
        let key = self.item_cache_key(label, ctx.text_input.is_none().then_some(&ctx.item.input));

        // Content-cache fast path: identical bytes already classified by a
        // model with this one's output settings -> reuse the stored output,
        // skip inference.
        if let Some(ch) = content_hash
            && let Some(rev) = key.as_deref()
        {
            match self
                .inner
                .storage
                .cache_lookup(ch, label, rev, ctx.fresh_after)
                .await
            {
                // A label repointed at another kind of model (a classifier
                // turned text reader, or back) at the same revision keeps
                // the old outputs in the cache; those are not its results.
                Ok(Some(output)) if !self.gives(label, &output) => {
                    tracing::debug!(task = %task_id, model = %label, "cached output of another kind; ignored");
                }
                Ok(Some(output)) => {
                    let done = self.done_result(label, output);
                    let stored = match self.store_result(task_id, idx, label, &done).await {
                        Ok(stored) => stored,
                        Err(err) => return SetOutcome::Unstored(err),
                    };
                    // A result that wasn't stored (its task was deleted, say)
                    // leaves no hint either.
                    if let Some(uh) = url_hash
                        && stored
                    {
                        self.store_url_hint(task_id, label, rev, uh, ch).await;
                    }
                    tracing::debug!(task = %task_id, item = idx, model = %label, "cache hit");
                    self.inner
                        .metrics
                        .cache_hits
                        .fetch_add(1, Ordering::Relaxed);
                    return SetOutcome::Finished(done);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(task = %task_id, model = %label, error = %e, "cache lookup failed");
                }
            }
        }

        // Best-effort: the result written after the run replaces it.
        if let Err(e) = self
            .inner
            .storage
            .upsert_model_result(
                task_id,
                idx,
                label,
                &ModelResult::processing(),
                self.fence(),
            )
            .await
        {
            tracing::warn!(
                task = %task_id, item = idx, model = %label, error = %e,
                "could not mark the model processing"
            );
        }

        // A video scan resuming from frames a previous run saved may mix in
        // frames of another config (they carry no key): its result isn't
        // cached, and carries no config revision. (Before the run: its own
        // frames are saved as it goes.)
        let resumed = ctx.text_input.is_none()
            && ctx.item.input.modality() == Modality::Video
            && !matches!(
                self.inner.storage.load_samples(task_id, idx, label).await,
                Ok(saved) if saved.is_empty()
            );

        tracing::debug!(task = %task_id, item = idx, model = %label, "running model");
        // The model's `timeout` bounds each individual classification — a single
        // image, or *each frame* of a video scan — not the whole video, and not
        // the time to load a cold model.
        let run = match ctx.text_input {
            Some(text) => self.run_on_text(label, ctx.fetched, text, ctx.cancel).await,
            None => {
                self.run_model(task_id, idx, label, ctx.item, ctx.fetched, ctx.cancel)
                    .await
            }
        };
        let outcome = match run {
            Ok(output) => {
                let mut done = self.done_result(label, output);
                if resumed {
                    done.config_revision = None;
                }
                SetOutcome::Finished(done)
            }
            Err(EngineError::Cancelled) => return SetOutcome::Cancelled,
            Err(e) => SetOutcome::Failed {
                result: self.failed_result(label, e.to_model_error()),
                transient: e.is_transient(),
            },
        };
        let result = match &outcome {
            SetOutcome::Finished(r) | SetOutcome::Failed { result: r, .. } => r,
            SetOutcome::Unstored(_) | SetOutcome::Cancelled => unreachable!("returned above"),
        };
        let stored = match self.store_result(task_id, idx, label, result).await {
            Ok(stored) => stored,
            Err(err) => return SetOutcome::Unstored(err),
        };
        // Cached only once its result is stored under the claim, and by writes
        // under the claim too: a run whose task was deleted (or taken over)
        // meanwhile doesn't cache the deleted content again, even before it
        // learns that its claim is gone.
        if let SetOutcome::Finished(ModelResult {
            output: Some(output),
            ..
        }) = &outcome
            && !resumed
            && stored
        {
            self.store_in_cache(
                task_id,
                label,
                key.as_deref(),
                content_hash,
                url_hash,
                output,
            )
            .await;
        }
        outcome
    }

    /// Store `label`'s result; whether it was written. A lost fence (the run
    /// lost its claim and writes nothing more) is `false`. A result that can't
    /// be stored is an error naming the model, so the item doesn't finish
    /// without it.
    async fn store_result(
        &self, task_id: &str, idx: usize, label: &str, result: &ModelResult,
    ) -> Result<bool, TaskError> {
        self.inner
            .storage
            .upsert_model_result(task_id, idx, label, result, self.fence())
            .await
            .map_err(|e| {
                tracing::error!(
                    task = %task_id, item = idx, model = %label, state = ?result.state, error = %e,
                    "could not store the model's result"
                );
                TaskError::internal(format!(
                    "could not store the result of model '{label}': {e}"
                ))
            })
    }

    /// Populate the content cache (and the url->content hint) after a successful
    /// model run. Best-effort.
    async fn store_in_cache(
        &self, task_id: &str, label: &str, key: Option<&str>, content_hash: Option<&str>,
        url_hash: Option<&str>, output: &ModelOutput,
    ) {
        let (Some(ch), Some(rev)) = (content_hash, key) else {
            return;
        };
        match self
            .inner
            .storage
            .cache_store(task_id, ch, label, rev, output, self.fence())
            .await
        {
            Ok(true) => {}
            // The claim is gone: no hint either.
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(task = %task_id, model = %label, error = %e, "cache store failed");
            }
        }
        if let Some(uh) = url_hash {
            self.store_url_hint(task_id, label, rev, uh, ch).await;
        }
    }

    /// Record the content a URL resolved to. Best-effort, fenced like the
    /// cached output.
    async fn store_url_hint(&self, task_id: &str, label: &str, rev: &str, url: &str, ch: &str) {
        let _ = self
            .inner
            .storage
            .url_cache_store(task_id, url, label, rev, ch, self.fence())
            .await;
    }

    /// Run an item through a named pipeline: its steps in `order`, each step's
    /// models concurrently (as in a parallel set), each step optionally gated by
    /// `stop_if`, checked once the whole step has finished. A gate firing skips
    /// every model of the remaining steps and completes the task normally. A
    /// model *failure* fails the whole pipeline: a transient one is retried up to
    /// `[app].max_retries` (finished models are kept), then the item is
    /// dead-lettered. The input was fetched once by the caller and is reused.
    #[allow(clippy::too_many_arguments)]
    async fn run_pipeline(
        &self, task_id: &str, idx: usize, mut item: Item, pipeline: &str, fetched: &Fetched,
        content_hash: Option<&str>, url_hash: Option<&str>, fresh_after: i64, cancel: &AtomicBool,
        permit: &mut Option<GatePermit>, priority: i32,
    ) {
        let live_config = self.config();
        let Some(config) = live_config.pipelines.get(pipeline) else {
            self.fail_item(
                task_id,
                idx,
                &item,
                TaskError::internal(format!("unknown pipeline '{pipeline}'")),
            )
            .await;
            return;
        };
        let steps = config.ordered_steps();
        let max_retries = self.config().app.max_retries;

        // The definition this run follows (a resumed run, after a reload or
        // on another instance, may follow another than the run before).
        let revision = apollo_inference::pipeline_revision(config);
        if item.pipeline_revision.as_deref() != Some(revision.as_str())
            && let Err(e) = self
                .inner
                .storage
                .set_item_pipeline_revision(task_id, idx, &revision, self.fence())
                .await
        {
            tracing::warn!(task = %task_id, item = idx, error = %e, "store the pipeline revision");
        }

        'attempt: loop {
            for (i, step) in steps.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    self.cancel_item(task_id, idx).await;
                    return;
                }

                // Models already finished (resume, or a prior attempt) are not
                // re-run; the step's gate is still checked below.
                let todo: Vec<String> = step
                    .models()
                    .iter()
                    .filter(|m| !model_done(&item, m))
                    .cloned()
                    .collect();
                if !todo.is_empty() {
                    // A step with an `input` classifies the text that model
                    // read; it finished in an earlier step (a failure there
                    // fails the pipeline before this step).
                    let text_input = match &step.input {
                        None => None,
                        Some(source) => {
                            match item.results.get(source).and_then(|r| r.output.as_ref()) {
                                Some(ModelOutput::Text(text)) => Some(text.clone()),
                                _ => {
                                    let err = TaskError::internal(format!(
                                        "pipeline '{pipeline}': model '{source}' read no text for step {}",
                                        step.order
                                    ));
                                    self.fail_item(task_id, idx, &item, err).await;
                                    return;
                                }
                            }
                        }
                    };
                    let ctx = ModelRun {
                        task_id,
                        idx,
                        item: &item,
                        fetched,
                        content_hash,
                        url_hash,
                        fresh_after,
                        cancel,
                        text_input: text_input.as_ref(),
                    };
                    let outcomes = futures::future::join_all(
                        todo.iter().map(|model| self.run_set_model(&ctx, model)),
                    )
                    .await;

                    // A permanent failure outranks a transient one.
                    let mut failure: Option<(TaskError, bool)> = None;
                    let mut cancelled = false;
                    for (model, outcome) in todo.into_iter().zip(outcomes) {
                        match outcome {
                            SetOutcome::Finished(result) => {
                                item.results.insert(model, result);
                            }
                            SetOutcome::Failed { result, transient } => {
                                if !matches!(failure, Some((_, false))) {
                                    let err = result.error.clone().unwrap_or_else(|| {
                                        TaskError::internal(format!("model '{model}' failed"))
                                    });
                                    failure = Some((err, transient));
                                }
                                item.results.insert(model, result);
                            }
                            SetOutcome::Unstored(err) => {
                                if !matches!(failure, Some((_, false))) {
                                    failure = Some((err, true));
                                }
                                // What a previous attempt left in memory isn't stored.
                                item.results.remove(&model);
                            }
                            SetOutcome::Cancelled => cancelled = true,
                        }
                    }
                    if cancelled {
                        self.cancel_item(task_id, idx).await;
                        return;
                    }
                    if let Some((err, transient)) = failure {
                        if transient && item.retries < max_retries {
                            if !self
                                .retry_after_failure(
                                    task_id, idx, &mut item, err, permit, priority, cancel,
                                )
                                .await
                            {
                                return;
                            }
                            continue 'attempt;
                        }
                        // Strict: a step failure fails the whole pipeline.
                        self.fail_item(task_id, idx, &item, err).await;
                        return;
                    }
                }

                if let (Some(stop), Some(gate)) = (&step.stop_if, step.gate_model())
                    && let Some(out) = item.results.get(gate).and_then(|r| r.output.as_ref())
                    && output_triggers(out, &stop.labels, stop.threshold)
                {
                    // Record whose gate fired, then mark every model of the later
                    // steps Skipped.
                    self.store_stopped_by(task_id, idx, &item, Some(gate)).await;
                    let later = steps.iter().skip(i + 1).flat_map(|s| s.models());
                    if let Err(err) = self.skip_models(task_id, idx, &mut item, later).await {
                        if item.retries < max_retries {
                            if !self
                                .retry_after_failure(
                                    task_id, idx, &mut item, err, permit, priority, cancel,
                                )
                                .await
                            {
                                return;
                            }
                            continue 'attempt;
                        }
                        self.fail_item(task_id, idx, &item, err).await;
                        return;
                    }
                    self.complete_item(task_id, idx).await;
                    return;
                }
            }
            break 'attempt;
        }

        // No gate fired. A resumed run whose gate no longer fires (its config
        // changed since: a reload, or another instance took the task over) ran
        // the later steps, so it clears the name an earlier run stored, unless
        // that run had already skipped some of them (skipped models are not
        // re-run): those were skipped by that gate.
        if !item
            .results
            .values()
            .any(|r| r.state == ModelState::Skipped)
        {
            self.store_stopped_by(task_id, idx, &item, None).await;
        }
        self.complete_item(task_id, idx).await;
    }

    /// Store whose gate stopped the pipeline, where that changed.
    async fn store_stopped_by(
        &self, task_id: &str, idx: usize, item: &Item, stopped_by: Option<&str>,
    ) {
        if stopped_by != item.stopped_by.as_deref()
            && let Err(e) = self
                .inner
                .storage
                .set_item_stopped_by(task_id, idx, stopped_by, self.fence())
                .await
        {
            tracing::warn!(task = %task_id, item = idx, error = %e, "store the gate that stopped the pipeline");
        }
    }

    /// Store `models` as Skipped, those not done yet. Stops at the first that
    /// can't be stored (see [`Engine::store_result`]).
    async fn skip_models(
        &self, task_id: &str, idx: usize, item: &mut Item, models: impl Iterator<Item = &String>,
    ) -> Result<(), TaskError> {
        for model in models {
            if !model_done(item, model) {
                let skipped = ModelResult::skipped();
                self.store_result(task_id, idx, model, &skipped).await?;
                item.results.insert(model.clone(), skipped);
            }
        }
        Ok(())
    }

    /// Whether the result cache is configured and enabled.
    fn cache_enabled(&self) -> bool {
        self.config().cache.as_ref().is_some_and(|c| c.enabled)
    }

    /// Lower bound (unix secs) on a cache entry's `created_at` for it to count as
    /// fresh: `now - ttl`, or `0` (no cutoff) when no TTL is configured.
    fn cache_fresh_after(&self) -> i64 {
        match self.config().cache.as_ref().and_then(|c| c.ttl_secs) {
            Some(ttl) => crate::queue::cutoff_before(crate::queue::now_unix(), ttl),
            None => 0,
        }
    }

    /// The key `label`'s results are cached under: its output fingerprint,
    /// from this run's config (the worker computing its results). `None` (no
    /// worker, its files couldn't be read, or a `pdq` list in the database):
    /// its results are neither looked up nor stored.
    pub(crate) fn cache_key(&self, label: &str) -> Option<Arc<str>> {
        self.live().registry.fingerprint(label)
    }

    /// [`Engine::cache_key`] for `label` run on `input` (`None`: on text read
    /// from it), kept apart per kind of media: the same bytes sent as an
    /// image and as a video give a classification and a scan.
    pub(crate) fn item_cache_key(&self, label: &str, input: Option<&Input>) -> Option<String> {
        let key = self.cache_key(label)?;
        Some(match input.map(Input::modality) {
            Some(Modality::Video) => format!("{key}:video"),
            Some(Modality::Audio) => format!("{key}:audio"),
            _ => key.to_string(),
        })
    }

    /// Persist an item's final `state`. `None` when it had already finished
    /// (another runner finished it): its runner reports it, this one doesn't.
    /// Otherwise whether its finished webhook is this process's to deliver
    /// (with webhooks off it was stored as delivered).
    async fn finish_item(
        &self, task_id: &str, idx: usize, state: ItemState, error: Option<&TaskError>,
    ) -> Option<bool> {
        // A run that lost its claim writes nothing more.
        if self.lost() {
            return None;
        }
        // The current webhook's, also for a task pinned to an older config.
        let live = self.current().live();
        let delivery = self.delivery(&live);
        match self
            .inner
            .storage
            .set_item_state(task_id, idx, state, error, self.fence(), delivery)
            .await
        {
            Ok(written) => {
                if !written {
                    tracing::info!(
                        task = %task_id, item = idx, state = state.as_str(),
                        "item already finished; not finishing it again"
                    );
                }
                written.then_some(delivery != Delivery::Off)
            }
            // Nothing was stored (each write is one atomic statement), so
            // nothing is reported; the run's final rollup, or the next run,
            // picks it up.
            Err(e) => {
                tracing::error!(
                    task = %task_id, item = idx, state = state.as_str(), error = %e,
                    "could not store the item's final state"
                );
                None
            }
        }
    }

    /// Finalize an item as completed: persist the state, roll up the task, and
    /// fire the terminal webhook.
    async fn complete_item(&self, task_id: &str, idx: usize) {
        let Some(claimed) = self
            .finish_item(task_id, idx, ItemState::Completed, None)
            .await
        else {
            return;
        };
        let delivering = claimed.then(|| self.start_delivery(task_id, idx)).flatten();
        self.inner.metrics.item_finished(ItemState::Completed);
        self.rollup_task_state(task_id).await;
        if let Some(delivering) = delivering {
            self.send_webhook(delivering).await;
        }
    }

    /// All-or-nothing URL fast path. If every not-yet-done model for this item
    /// resolves through the url->content-hash->result chain (fresh per the TTL),
    /// persist those results and return true. On a miss, nothing is persisted
    /// and it returns false so the caller fetches and hashes the actual bytes
    /// instead. A result that can't be stored also returns false, after the
    /// content hash and the results stored before it; the normal run then
    /// writes them again. Hits are counted only when all are stored, so the
    /// normal run's own cache hits don't count them twice.
    async fn try_url_cache(&self, task_id: &str, idx: usize, item: &Item, url: &Url) -> bool {
        // A local file's path says nothing about its bytes.
        if apollo_media::fetch::is_local_source(&url.main) {
            return false;
        }
        let fresh_after = self.cache_fresh_after();
        let url_hash = blake3_hex(url.main.as_bytes());
        let mut resolved: Vec<(String, ModelOutput)> = Vec::new();
        // The content the results came from, when they all came from the same.
        let mut content: Option<Option<String>> = None;
        for label in &item.models {
            if model_done(item, label) {
                continue;
            }
            let Some(rev) = self.item_cache_key(label, Some(&item.input)) else {
                return false;
            };
            let content_hash = match self
                .inner
                .storage
                .url_cache_lookup(&url_hash, label, &rev, fresh_after)
                .await
            {
                Ok(Some(ch)) => ch,
                _ => return false,
            };
            match self
                .inner
                .storage
                .cache_lookup(&content_hash, label, &rev, fresh_after)
                .await
            {
                // Not the kind of output the model gives now (see
                // `run_set_model`): run the item instead.
                Ok(Some(output)) if self.gives(label, &output) => {
                    resolved.push((label.clone(), output));
                }
                _ => return false,
            }
            content = match content {
                None => Some(Some(content_hash)),
                Some(Some(seen)) if seen == content_hash => Some(Some(seen)),
                Some(_) => Some(None),
            };
        }
        // Not stored: the item is fetched, rather than finished without its
        // content's hash.
        if let Some(Some(ch)) = content
            && !matches!(
                self.inner
                    .storage
                    .set_item_content_hash(task_id, idx, &ch, self.fence())
                    .await,
                Ok(true)
            )
        {
            return false;
        }
        let hits = resolved.len() as u64;
        for (label, output) in resolved {
            // A result that can't be stored: the item runs as if nothing
            // were cached (the results stored so far are written again).
            if self
                .store_result(task_id, idx, &label, &self.done_result(&label, output))
                .await
                .is_err()
            {
                return false;
            }
        }
        self.inner
            .metrics
            .cache_hits
            .fetch_add(hits, Ordering::Relaxed);
        true
    }

    /// Mark an item cancelled (preserving any results already produced), roll the
    /// task state up, and fire the terminal webhook.
    pub(crate) async fn cancel_item(&self, task_id: &str, idx: usize) {
        let cancelled = TaskError::cancelled("cancelled");
        let Some(claimed) = self
            .finish_item(task_id, idx, ItemState::Cancelled, Some(&cancelled))
            .await
        else {
            return;
        };
        let delivering = claimed.then(|| self.start_delivery(task_id, idx)).flatten();
        self.inner.metrics.item_finished(ItemState::Cancelled);
        self.rollup_task_state(task_id).await;
        if let Some(delivering) = delivering {
            self.send_webhook(delivering).await;
        }
    }

    /// Mark the item (and its not-yet-done models) failed, in one write, then
    /// fire the webhook. Preserves results from models that already finished on
    /// a prior run, and the errors of models that already failed. If the item
    /// finished meanwhile (elsewhere), nothing is written or reported.
    pub(crate) async fn fail_item(&self, task_id: &str, idx: usize, item: &Item, err: TaskError) {
        if self.lost() {
            return;
        }
        let models: Vec<String> = item
            .models
            .iter()
            .filter(|label| {
                let failed = item
                    .results
                    .get(*label)
                    .is_some_and(|r| r.state == ModelState::Failed);
                !model_done(item, label) && !failed
            })
            .cloned()
            .collect();
        let live = self.current().live();
        let delivery = self.delivery(&live);
        match self
            .inner
            .storage
            .set_item_failed(task_id, idx, &err, &models, self.fence(), delivery)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!(task = %task_id, item = idx, "item already finished; not failing it");
                return;
            }
            // Nothing was stored, so nothing is reported (see finish_item).
            Err(e) => {
                tracing::error!(task = %task_id, item = idx, error = %e, "could not store the item's failure");
                return;
            }
        }
        // With webhooks off it was stored as delivered.
        let delivering = (delivery != Delivery::Off)
            .then(|| self.start_delivery(task_id, idx))
            .flatten();
        self.inner.metrics.item_finished(ItemState::Failed);
        self.rollup_task_state(task_id).await;
        if let Some(delivering) = delivering {
            self.send_webhook(delivering).await;
        }
    }

    /// Recompute the task's lifecycle state from its items and persist it when it
    /// changed. Called as each item reaches a terminal state, so the task flips to
    /// `Completed` exactly when its last item does (and the webhook payload then
    /// carries the correct task state). A task already in a terminal state
    /// (cancelled, failed) keeps it.
    ///
    /// A storage error would leave the task unfinished although its items are,
    /// so this tries again a little later. If it still can't, the finished
    /// webhook's delivery rolls the task up (see `push_webhook`), and failing
    /// that the next start does.
    pub async fn rollup_task_state(&self, task_id: &str) {
        for pause in [0, 500, 2000] {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            // Checked each time: the lease may be lost meanwhile.
            if self.lost() || self.try_rollup_task_state(task_id).await {
                return;
            }
        }
        tracing::error!(task = %task_id, "could not roll up the task's state; left for later");
    }

    /// One go at [`Engine::rollup_task_state`]: `false` on a storage error.
    async fn try_rollup_task_state(&self, task_id: &str) -> bool {
        let task = match self.inner.storage.get_task(task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "rollup: could not load the task");
                return false;
            }
        };
        let state = if aggregate::task_terminal(task.state) {
            task.state
        } else {
            let desired = aggregate::task_state_for(&task);
            if desired != task.state
                && let Err(e) = self
                    .inner
                    .storage
                    .set_task_state(task_id, desired, self.fence())
                    .await
            {
                tracing::warn!(task = %task_id, error = %e, "failed to roll up task state");
                return false;
            }
            desired
        };
        // Once the task is finished for good and no item can still be reading
        // them, remove any staged upload files. They persist across restarts (so
        // resume can re-read them) and are cleaned exactly here — including for
        // cancelled and failed tasks.
        if aggregate::task_terminal(state)
            && task
                .items
                .iter()
                .all(|it| aggregate::item_terminal(it.state))
        {
            self.cleanup_uploads(&task.items);
        }
        true
    }

    /// Best-effort removal of `Input::Bytes` upload files for a finished task.
    fn cleanup_uploads(&self, items: &[Item]) {
        self.remove_uploads(items.iter().filter_map(|item| match &item.input {
            Input::Bytes { path, .. } => Some(path.as_path()),
            _ => None,
        }));
    }

    /// Best-effort removal of the files among `paths` that are staged uploads
    /// in this node's upload directory (any other path is left alone).
    pub(crate) fn remove_uploads<'a>(&self, paths: impl IntoIterator<Item = &'a std::path::Path>) {
        for path in paths {
            if !self.is_staged_upload(path) {
                continue;
            }
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "failed to remove upload file"
                    );
                    continue;
                }
            }
            self.inner
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(path);
        }
    }

    /// The worker of model `label`, once its weights are loaded, the
    /// model's input shape, and the model's config in the snapshot the worker
    /// was taken from: what the worker was built with, whatever a reload
    /// changes while it loads. A cold model may download and load for up to
    /// [`MODEL_LOAD_TIMEOUT`] before the per-classification clock starts, so
    /// first use is not reported as a timeout.
    async fn loaded(
        &self, label: &str,
    ) -> Result<(Arc<ModelHandle>, InputShape, ModelConfig), EngineError> {
        let live = self.live();
        let (Some(handle), Some(model)) = (live.registry.get(label), live.config.models.get(label))
        else {
            return Err(EngineError::UnknownModel(label.to_string()));
        };
        let model = model.clone();
        drop(live);
        match tokio::time::timeout(MODEL_LOAD_TIMEOUT, handle.ensure_loaded()).await {
            Ok(loaded) => Ok((handle, loaded?, model)),
            Err(_) => Err(EngineError::ModelUnavailable(format!(
                "model '{label}' did not load within {}s",
                MODEL_LOAD_TIMEOUT.as_secs()
            ))),
        }
    }

    /// Run a single model against the already-fetched input, choosing the path by
    /// input modality (image → one classification; video → per-frame scan) and
    /// by what the model gives (a model that reads text reads the image, or the
    /// video's sampled frames).
    async fn run_model(
        &self, task_id: &str, idx: usize, label: &str, item: &Item, fetched: &Fetched,
        cancel: &AtomicBool,
    ) -> Result<ModelOutput, EngineError> {
        // The config the worker was built with: whether the worker leaves
        // its hashes for a database list to match must agree with whether
        // this run matches them, whatever a reload changes meanwhile.
        let (handle, shape, model) = self.loaded(label).await?;
        let reads_text = model.architecture.output() == OutputKind::Text;
        // One copy of a database blocklist for the whole run, matched with
        // this run's config, whatever changes meanwhile.
        let blocklist = self.blocklist_copy(&model, label)?;

        let timeout = self.model_timeout(label);
        match (item.input.modality(), fetched) {
            (Modality::Image, Fetched::Image(still)) if reads_text => {
                // An image too long and thin for the model fails for good,
                // not as a read to retry.
                let (w, h) = (still.full.width, still.full.height);
                if apollo_inference::read_size(&model, w, h).is_none() {
                    return Err(EngineError::Incompatible(format!(
                        "model '{label}' cannot read a {w}x{h} image (its sides are too far apart)"
                    )));
                }
                // The model sizes the image itself, from the full one.
                let on_timeout = format!("model '{label}' timed out reading an image");
                let text = with_timeout(
                    timeout,
                    handle.read_image(Arc::clone(&still.full)),
                    &on_timeout,
                )
                .await?;
                Ok(ModelOutput::Text(TextOutput::still(text)))
            }
            (Modality::Video, Fetched::Video { info, share, .. }) if reads_text => {
                let scan = FrameScanRun {
                    task_id,
                    idx,
                    label,
                    handle: &handle,
                    share,
                    info,
                    input_size: 0,
                    timeout,
                    cancel,
                    blocklist: None,
                };
                self.run_text_scan(&scan).await
            }
            (Modality::Image, Fetched::Image(still)) => {
                // One image: the whole classification is bounded by `timeout`,
                // which starts once the image is resized for the model.
                let img = still.input_for(shape).await?;
                let on_timeout = format!("model '{label}' timed out classifying image");
                let mut c = with_timeout(timeout, handle.classify_image(img), &on_timeout).await?;
                match &blocklist {
                    Some(list) => {
                        c = self
                            .match_blocklist(list, vec![c])
                            .await?
                            .pop()
                            .expect("one classification in, one out");
                    }
                    None => unmatched(label, std::slice::from_ref(&c))?,
                }
                Ok(ModelOutput::Classification(c))
            }
            (Modality::Text, Fetched::Text(text)) => {
                // One text, all its windows: bounded by `timeout`.
                let on_timeout = format!("model '{label}' timed out classifying text");
                let c = with_timeout(timeout, handle.classify_text(Arc::clone(text)), &on_timeout)
                    .await?;
                Ok(ModelOutput::Classification(c))
            }
            (Modality::Video, Fetched::Video { info, share, .. }) => {
                // Video: an image classifier over sampled frames, each frame bounded
                // by `timeout` (applied inside run_frame_scan).
                let scan = FrameScanRun {
                    task_id,
                    idx,
                    label,
                    handle: &handle,
                    share,
                    info,
                    input_size: shape.size,
                    timeout,
                    cancel,
                    blocklist: blocklist.as_ref(),
                };
                self.run_frame_scan(&scan).await
            }
            _ => Err(EngineError::Incompatible(format!(
                "input/model mismatch for '{label}'"
            ))),
        }
    }

    /// A model that reads text, over a video: the frames its strategy's steps
    /// plan (early exit, confirmation and refining work from scores, so they
    /// have nothing to act on), extracted at the size the model reads them at
    /// and read one at a time, each bounded by `timeout`. The model reads one
    /// image at a time anyway, and a frame waiting behind this scan's others
    /// would spend its timeout on their reads. Text repeated on consecutive
    /// frames becomes one timed part. Not checkpointed: an interrupted scan
    /// reads its frames again.
    async fn run_text_scan(&self, scan: &FrameScanRun<'_>) -> Result<ModelOutput, EngineError> {
        let FrameScanRun {
            task_id,
            idx,
            label,
            handle,
            share,
            info,
            timeout,
            cancel,
            ..
        } = *scan;
        let model = self.model_cfg(label)?;
        let strategy = self.strategy_for(&model)?;
        let (width, height) = apollo_inference::read_size(&model, info.width, info.height)
            .ok_or_else(|| {
                EngineError::Incompatible(format!(
                    "model '{label}' cannot read {}x{} frames (their sides are too far apart)",
                    info.width, info.height
                ))
            })?;
        let budget = strategy.max_frames.map(|m| m as usize);
        let mut planner =
            apollo_media::Planner::new(info, &strategy.sampling, budget, scan_seed(task_id, idx));
        let on_timeout = format!("model '{label}' timed out reading a video frame");
        let metrics = self.inner.metrics.model(label);
        let mut read: Vec<(f64, String)> = Vec::new();
        // Held while the step before its probe is read; dropping it cancels.
        let mut _warmup: Option<apollo_media::Warmup> = None;
        while let Some(step) = planner.next_step(share).await? {
            _warmup = planner.upcoming().and_then(|next| share.warm(next));
            for chunk in step.chunks(READ_CHUNK) {
                if cancel.load(Ordering::SeqCst) {
                    return Err(EngineError::Cancelled);
                }
                let frames = share
                    .frames_sized(&frame_requests(chunk), width, height)
                    .await?;
                for (fref, img) in chunk.iter().zip(frames) {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(EngineError::Cancelled);
                    }
                    let text = with_timeout(timeout, handle.read_image(img), &on_timeout).await?;
                    read.push((fref.timestamp, text));
                    metrics.scan_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        metrics.scans.fetch_add(1, Ordering::Relaxed);
        read.sort_by(|a, b| a.0.total_cmp(&b.0));
        tracing::debug!(model = %label, frames = read.len(), "text scan done");
        Ok(ModelOutput::Text(TextOutput::from_frames(
            read.iter().map(|(at, text)| (*at, text.as_str())),
        )))
    }

    /// Classify text an earlier pipeline step read (`input = "<model>"`): an
    /// image's text once, giving a classification (with no predictions when
    /// there is no text); a video's parts one by one, giving a scan of them —
    /// each label's highest score, and segments where the model's `trigger`
    /// labels reach its threshold. The video's frames without text count as
    /// clear samples for the segments (ending one, and bounding it), but are
    /// not listed. Parts go to the model a batch at a time, each
    /// classification bounded by the model's `timeout` from when its batch
    /// is sent, and a cancel stops between batches.
    async fn run_on_text(
        &self, label: &str, fetched: &Fetched, text: &TextOutput, cancel: &AtomicBool,
    ) -> Result<ModelOutput, EngineError> {
        let timeout = self.model_timeout(label);
        let on_timeout = format!("model '{label}' timed out classifying text");
        if let Fetched::Video { info, .. } = fetched {
            let model = self.model_cfg(label)?;
            let batch = model.max_concurrent.max(1) as usize;
            let mut samples = Vec::with_capacity(text.parts.len() + text.blank.len());
            if !text.parts.is_empty() {
                let (handle, ..) = self.loaded(label).await?;
                for (n, chunk) in text.parts.chunks(batch).enumerate() {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(EngineError::Cancelled);
                    }
                    let calls = chunk.iter().map(|part| {
                        with_timeout(
                            timeout,
                            handle.classify_text(Arc::from(part.text.as_str())),
                            &on_timeout,
                        )
                    });
                    let results = futures::future::join_all(calls).await;
                    for (i, (part, classification)) in chunk.iter().zip(results).enumerate() {
                        samples.push(Sample {
                            index: (n * batch + i) as u32,
                            start: part.start,
                            end: part.end,
                            classification: classification?,
                        });
                    }
                }
            }
            let parts = samples.len() as u32;
            for (i, &at) in text.blank.iter().enumerate() {
                samples.push(Sample::frame(
                    parts + i as u32,
                    at,
                    Classification::default(),
                ));
            }
            let flagging = model
                .trigger
                .as_ref()
                .map(|TriggerConfig { labels, threshold }| aggregate::Flagging {
                    labels,
                    threshold: *threshold,
                    rule: None,
                });
            let mut scan = aggregate::scan(samples, Aggregation::Max, flagging, info.duration);
            scan.samples.retain(|s| s.index < parts);
            return Ok(ModelOutput::Scan(scan));
        }
        if text.text.trim().is_empty() {
            return Ok(ModelOutput::Classification(Classification::default()));
        }
        let (handle, ..) = self.loaded(label).await?;
        let c = with_timeout(
            timeout,
            handle.classify_text(Arc::from(text.text.as_str())),
            &on_timeout,
        )
        .await?;
        Ok(ModelOutput::Classification(c))
    }

    /// Fetch the input once: download (with fallback), then decode an image or
    /// probe a video. `known` is the item's stored content hash: an upload
    /// ([`Input::Bytes`]) that has one, hashed while it was staged, is not
    /// hashed again. A URL's content may have changed since, so it always is.
    /// A cancel ends a download at once; a decode or hash runs to its end, so
    /// the item's slot isn't given back while it still uses memory and CPU.
    async fn fetch_item(
        &self, input: &Input, known: Option<&str>, cancel: &AtomicBool,
    ) -> Result<FetchedInput, EngineError> {
        let known = match input {
            Input::Bytes { .. } => known.map(str::to_string),
            _ => None,
        };
        if let Input::Bytes { path, .. } = input
            && !self.is_staged_upload(path)
        {
            return Err(EngineError::Media(MediaError::Refused(format!(
                "{} is not an upload this server staged",
                path.display()
            ))));
        }
        let (media, video) = match input {
            Input::Image(url) => (self.fetch_url(url, cancel).await?, false),
            Input::Video(url) => (self.fetch_url(url, cancel).await?, true),
            Input::Text(text) => return self.text_input(text.as_str().into(), None),
            Input::Bytes {
                path,
                kind: MediaKind::Text,
            } => {
                let bytes = LocalMedia::adopt(path.clone()).read_bytes()?;
                let text = String::from_utf8(bytes).map_err(|_| {
                    EngineError::Media(MediaError::Decode("the uploaded text is not UTF-8".into()))
                })?;
                return self.text_input(text.into(), known);
            }
            Input::Bytes { path, kind } => (
                LocalMedia::adopt(path.clone()),
                match kind {
                    MediaKind::Image => false,
                    MediaKind::Video => true,
                    MediaKind::Audio | MediaKind::Text => {
                        return Err(EngineError::Incompatible(
                            "audio inputs are not supported yet".into(),
                        ));
                    }
                },
            ),
            Input::Audio(_) => {
                return Err(EngineError::Incompatible(
                    "audio inputs are not supported yet".into(),
                ));
            }
        };
        let used_fallback = media.used_fallback();
        let (fetched, content_hash) = if video {
            self.video_from_media(media, known).await?
        } else {
            self.image_from_media(media, known).await?
        };
        Ok(FetchedInput {
            fetched,
            content_hash,
            used_fallback,
        })
    }

    /// A text input, checked against `[limits].max_text` and hashed (unless
    /// its hash is `known`).
    fn text_input(
        &self, text: Arc<str>, known: Option<String>,
    ) -> Result<FetchedInput, EngineError> {
        if let Some(max) = self.config().limits.max_text_bytes()
            && text.len() as u64 > max
        {
            return Err(EngineError::Media(MediaError::Decode(format!(
                "the text is {} bytes, over the {max}-byte limit ([limits].max_text)",
                text.len()
            ))));
        }
        let content_hash = Some(known.unwrap_or_else(|| blake3_hex(text.as_bytes())));
        Ok(FetchedInput {
            fetched: Fetched::Text(text),
            content_hash,
            used_fallback: false,
        })
    }

    /// Fetch a URL input (with its fallback), recording the time and size. A
    /// cancel drops the download, which closes its connection and removes what
    /// it had stored.
    async fn fetch_url(&self, url: &Url, cancel: &AtomicBool) -> Result<LocalMedia, EngineError> {
        let started = std::time::Instant::now();
        let limits = self.live().fetch_limits.clone();
        let media = self
            .unless_cancelled(apollo_media::fetch(url, &limits), cancel)
            .await
            .ok_or(EngineError::Cancelled)??;
        let metrics = &self.inner.metrics;
        metrics.fetch_seconds.observe_duration(started.elapsed());
        if let Ok(meta) = std::fs::metadata(media.path()) {
            metrics.fetch_bytes.fetch_add(meta.len(), Ordering::Relaxed);
        }
        Ok(media)
    }

    /// Decode `media` as an image, hashing its raw bytes (unless the hash is
    /// `known`).
    async fn image_from_media(
        &self, media: LocalMedia, known: Option<String>,
    ) -> Result<(Fetched, Option<String>), EngineError> {
        let bytes = media.read_bytes()?;
        let hash = Some(known.unwrap_or_else(|| blake3_hex(&bytes)));
        let max_pixels = self.live().max_pixels;
        let img =
            tokio::task::spawn_blocking(move || apollo_media::decode_image(&bytes, max_pixels))
                .await
                .map_err(|e| EngineError::Join(e.to_string()))??;
        Ok((Fetched::Image(StillImage::new(img)), hash))
    }

    /// Probe `media` as a video, hashing the file (unless the hash is
    /// `known`). A hash failure leaves the item without a content hash (and
    /// uncached), never an error.
    async fn video_from_media(
        &self, media: LocalMedia, known: Option<String>,
    ) -> Result<(Fetched, Option<String>), EngineError> {
        // Read the keyframe positions, which plan the frame extraction runs,
        // while the video is probed. Dropped (stopping it) if the video is refused.
        let mut keyframes = Background(tokio::spawn({
            let path = media.path().to_path_buf();
            async move { apollo_media::ffmpeg::keyframe_packet_times(&path).await }
        }));
        let info = apollo_media::probe(media.path()).await?;
        let max = self.config().limits.max_video_seconds;
        if max > 0 && info.duration > max as f64 {
            return Err(EngineError::Incompatible(format!(
                "video is {:.0}s, over the {max}s limit",
                info.duration
            )));
        }
        // Reject oversized frames up front, before ffmpeg decodes (and PNG-encodes)
        // any of them at full resolution.
        if let Some(max_px) = self.live().max_pixels {
            let px = u64::from(info.width) * u64::from(info.height);
            if px > max_px {
                return Err(EngineError::Media(MediaError::Decode(format!(
                    "video frames are {}x{} ({px} pixels), over the {max_px}-pixel limit",
                    info.width, info.height
                ))));
            }
        }
        let hash = match known {
            Some(hash) => Some(hash),
            None => {
                let p = media.path().to_path_buf();
                tokio::task::spawn_blocking(move || blake3_file(&p))
                    .await
                    .ok()
                    .and_then(std::result::Result::ok)
            }
        };
        let keyframes = (&mut keyframes.0).await.ok().and_then(Result::ok);
        let share = Arc::new(
            VideoShare::new(media.path().to_path_buf(), info.clone())
                .with_keyframe_packets(keyframes),
        );
        Ok((
            Fetched::Video {
                _media: media,
                info,
                share,
            },
            hash,
        ))
    }

    /// Image-classifier over a video: plan frames per the model's strategy one
    /// step at a time, skip frames already classified (resume), and classify the
    /// rest, stopping early when a trigger fires (later steps are then never
    /// planned). With the strategy's `confirm`, a frame reaching the
    /// trigger only counts once enough frames close to it agree (frames are
    /// sampled there when the plan has none). If nothing triggers and the
    /// strategy has `refine` steps, frames around the ambiguous scores are
    /// planned from the results and classified the same way. Rolls up into a
    /// `Scan`, with the segments where the trigger fired.
    async fn run_frame_scan(&self, scan: &FrameScanRun<'_>) -> Result<ModelOutput, EngineError> {
        let FrameScanRun {
            task_id,
            idx,
            label,
            share,
            info,
            ..
        } = *scan;
        let model = self.model_cfg(label)?;
        let strategy = self.strategy_for(&model)?;
        let trigger = Trigger::for_scan(&strategy, &model);
        let scan_metrics = self.inner.metrics.model(label);
        let result = |frames: Vec<Sample>, stopped_early: bool| {
            scan_metrics.scans.fetch_add(1, Ordering::Relaxed);
            if stopped_early {
                scan_metrics
                    .scan_early_exits
                    .fetch_add(1, Ordering::Relaxed);
            }
            Ok(ModelOutput::Scan(aggregate::scan(
                frames,
                strategy.aggregation,
                trigger.as_ref().map(Trigger::flagging),
                info.duration,
            )))
        };

        let budget = strategy.max_frames.map(|m| m as usize);

        // Seed from frames already persisted on a previous run.
        let mut frames = self.inner.storage.load_samples(task_id, idx, label).await?;
        let done_idx: HashSet<u32> = frames.iter().map(|f| f.index).collect();

        // A resumed scan may already have hit its trigger before the interruption
        // (crash after the frame checkpoint, before the result was written), or
        // been interrupted while confirming one.
        if let Some(t) = trigger.as_ref() {
            let fired = match t.rule {
                None => frames.iter().any(|f| t.reached(f)),
                Some(_) => {
                    let candidates: Vec<FrameRef> = frames
                        .iter()
                        .filter(|f| t.candidate(f))
                        .map(frame_ref)
                        .collect();
                    self.confirm_candidates(scan, &model, t, &candidates, &mut frames)
                        .await?
                }
            };
            if t.stop && fired {
                return result(frames, true);
            }
        }

        // Plan lazily: a step that needs a probe still running — like scene
        // detection's full decode — is only planned once the steps before it
        // were classified without a trigger. Steps that need no probe (or whose
        // probe has finished) join the same batch, so frames still go through
        // ffmpeg and the model together. While a batch is classified, the next
        // step's probe runs in the background; it is cancelled if the scan stops
        // first. Indices run on across steps, so a resumed scan plans the same
        // frames and skips the ones it already has.
        let mut planner = apollo_media::Planner::new(
            info,
            &strategy.sampling,
            budget,
            scan_seed(scan.task_id, scan.idx),
        );
        let mut plan: Vec<FrameRef> = Vec::new();
        let mut stopped = false;
        // Held while the batch before its step is classified; dropping it cancels.
        let mut _warmup: Option<apollo_media::Warmup> = None;
        while let Some(mut batch) = planner.next_step(share).await? {
            while planner.upcoming().is_some_and(|next| share.ready(next))
                && let Some(more) = planner.next_step(share).await?
            {
                batch.extend(more);
            }
            _warmup = planner.upcoming().and_then(|next| share.warm(next));
            let pending: Vec<FrameRef> = batch
                .iter()
                .filter(|f| !done_idx.contains(&f.index))
                .copied()
                .collect();
            tracing::debug!(
                model = %label,
                frames = batch.len(),
                resuming_from = batch.len() - pending.len(),
                "frame scan steps planned"
            );
            plan.extend(batch);
            if self
                .classify_frames(scan, &model, trigger.as_ref(), &pending, &mut frames)
                .await?
            {
                stopped = true;
                break;
            }
        }

        // Look closer around ambiguous scores. Planned only once every planned
        // frame is classified, from their stored scores, so a resumed scan plans
        // the same frames and skips the ones it already has. With confirmation,
        // an unconfirmed frame counts as its surroundings here too.
        let has_refine = strategy
            .sampling
            .iter()
            .any(|s| s.method == SamplingKind::Refine);
        if !stopped
            && has_refine
            && let Some(t) = trigger.as_ref()
        {
            let all: Vec<(f64, f32)> = frames.iter().map(|f| (f.start, t.score(f))).collect();
            let effective = match t.rule {
                Some(rule) => apollo_media::confirm::confirmed_scores(&all, t.threshold, rule),
                None => all.iter().map(|&(_, s)| s).collect(),
            };
            let by_index: HashMap<u32, f32> = frames
                .iter()
                .zip(effective)
                .map(|(f, score)| (f.index, score))
                .collect();
            let scored: Vec<(FrameRef, f32)> = plan
                .iter()
                .filter_map(|f| by_index.get(&f.index).map(|&score| (*f, score)))
                .collect();
            let extra = apollo_media::refine_plan(
                info,
                &strategy.sampling,
                &scored,
                t.threshold,
                plan.len() as u32,
                budget.map_or(usize::MAX, |b| b.saturating_sub(plan.len())),
            );
            let pending: Vec<FrameRef> = extra
                .into_iter()
                .filter(|f| !done_idx.contains(&f.index))
                .collect();
            tracing::debug!(model = %label, frames = pending.len(), "frame scan refining");
            self.classify_frames(scan, &model, Some(t), &pending, &mut frames)
                .await?;
        }

        let shared = share.stats();
        tracing::debug!(
            model = %label,
            probes_run = shared.probes_run,
            probes_shared = shared.probes_shared,
            frames_decoded = shared.frames_decoded,
            frames_shared = shared.frames_shared,
            "frame scan done (video totals so far)"
        );
        result(frames, stopped)
    }

    /// Classify `pending` frames in order, appending results to `frames`.
    /// Frames are extracted [`EXTRACT_CHUNK`] at a time by one ffmpeg pass at the
    /// model's input size, the next chunk extracted while the current one is
    /// classified; classification goes in worker-sized batches, each persisted as
    /// one checkpoint. Returns whether a trigger fired and stopped the scan.
    async fn classify_frames(
        &self, scan: &FrameScanRun<'_>, model: &ModelConfig, trigger: Option<&Trigger>,
        pending: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<bool, EngineError> {
        let FrameScanRun {
            share,
            input_size,
            cancel,
            ..
        } = *scan;
        let batch = model.max_concurrent.max(1) as usize;

        let chunks: Vec<&[FrameRef]> = pending.chunks(EXTRACT_CHUNK.max(batch)).collect();
        let extract = |chunk: &[FrameRef]| {
            let share = Arc::clone(share);
            let requests = frame_requests(chunk);
            Prefetch(tokio::spawn(async move {
                share.frames(&requests, input_size).await
            }))
        };

        let mut next = chunks.first().map(|c| extract(c));
        for (n, chunk) in chunks.iter().enumerate() {
            // Cancellation checkpoint between extraction chunks.
            if cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Cancelled);
            }
            let images = match next.take() {
                Some(mut prefetch) => (&mut prefetch.0)
                    .await
                    .map_err(|e| EngineError::Join(e.to_string()))??,
                None => break,
            };
            // Start extracting the next chunk while this one is classified.
            next = chunks.get(n + 1).map(|c| extract(c));

            for (refs, imgs) in chunk.chunks(batch).zip(images.chunks(batch)) {
                if cancel.load(Ordering::SeqCst) {
                    return Err(EngineError::Cancelled);
                }
                let (mut checkpoint, failure) = self.classify_batch(scan, refs, imgs).await;
                // Without confirmation the first frame reaching the trigger stops
                // the scan; the rest of the batch is not kept.
                let mut stop = false;
                if let Some(t) = trigger.filter(|t| t.stop && t.rule.is_none())
                    && let Some(at) = checkpoint.iter().position(|f| t.reached(f))
                {
                    checkpoint.truncate(at + 1);
                    stop = true;
                }
                // Persist what this batch produced, even if a frame failed, so a
                // retry or resume does not redo it.
                self.save_checkpoint(scan, &checkpoint).await;
                let candidates: Vec<FrameRef> = match trigger {
                    Some(t) if t.rule.is_some() => checkpoint
                        .iter()
                        .filter(|f| t.candidate(f))
                        .map(frame_ref)
                        .collect(),
                    _ => Vec::new(),
                };
                frames.extend(checkpoint);
                if let Some(e) = failure {
                    return Err(e);
                }
                if stop {
                    return Ok(true);
                }
                if let Some(t) = trigger
                    && !candidates.is_empty()
                    && self
                        .confirm_candidates(scan, model, t, &candidates, frames)
                        .await?
                    && t.stop
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Decide `candidates` (frames that reached the trigger) under the strategy's
    /// confirmation rule, first sampling around those the scan has no frames
    /// near (see [`apollo_media::confirm::targets`]; frames already classified,
    /// e.g. before a resume, are reused). Returns whether any is confirmed.
    async fn confirm_candidates(
        &self, scan: &FrameScanRun<'_>, model: &ModelConfig, trigger: &Trigger,
        candidates: &[FrameRef], frames: &mut Vec<Sample>,
    ) -> Result<bool, EngineError> {
        let Some(rule) = trigger.rule else {
            return Ok(false);
        };
        // Which candidates the frames so far already confirm.
        let confirmed = |frames: &[Sample]| -> Vec<bool> {
            let scored: Vec<(f64, f32)> =
                frames.iter().map(|f| (f.start, trigger.score(f))).collect();
            candidates
                .iter()
                .map(|c| {
                    frames
                        .iter()
                        .position(|f| f.index == c.index)
                        .is_some_and(|i| {
                            apollo_media::confirm::is_confirmed(&scored, i, trigger.threshold, rule)
                        })
                })
                .collect()
        };
        let before = confirmed(frames);
        if trigger.stop && before.contains(&true) {
            return Ok(true);
        }

        // Sample around the others, where the scan has no frames yet.
        let mut targets: Vec<FrameRef> = Vec::new();
        for (c, _) in candidates.iter().zip(&before).filter(|(_, done)| !**done) {
            for t in apollo_media::confirm::targets(scan.info, c, rule) {
                let near = |u: f64| (u - t.timestamp).abs() <= apollo_media::DEDUPE_TOLERANCE;
                let have = frames.iter().any(|f| f.index == t.index || near(f.start))
                    || targets.iter().any(|x| near(x.timestamp));
                if !have {
                    targets.push(t);
                }
            }
        }
        if !targets.is_empty() {
            tracing::debug!(model = %scan.label, frames = targets.len(), "confirming a trigger");
            self.classify_refs(scan, model, &targets, frames).await?;
        }
        Ok(confirmed(frames).contains(&true))
    }

    /// Extract and classify `refs` (in worker-sized batches, each persisted as a
    /// checkpoint), appending the results to `frames`.
    async fn classify_refs(
        &self, scan: &FrameScanRun<'_>, model: &ModelConfig, refs: &[FrameRef],
        frames: &mut Vec<Sample>,
    ) -> Result<(), EngineError> {
        let batch = model.max_concurrent.max(1) as usize;
        for chunk in refs.chunks(EXTRACT_CHUNK.max(batch)) {
            if scan.cancel.load(Ordering::SeqCst) {
                return Err(EngineError::Cancelled);
            }
            let images = scan
                .share
                .frames(&frame_requests(chunk), scan.input_size)
                .await?;
            for (refs, imgs) in chunk.chunks(batch).zip(images.chunks(batch)) {
                let (checkpoint, failure) = self.classify_batch(scan, refs, imgs).await;
                self.save_checkpoint(scan, &checkpoint).await;
                frames.extend(checkpoint);
                if let Some(e) = failure {
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Classify one batch of extracted frames, issued concurrently so the worker
    /// merges it into one forward pass; each frame is bounded by the per-frame
    /// timeout. Returns the frames classified before the first failure, and that
    /// failure.
    async fn classify_batch(
        &self, scan: &FrameScanRun<'_>, refs: &[FrameRef], imgs: &[Arc<DecodedImage>],
    ) -> (Vec<Sample>, Option<EngineError>) {
        let timeout_msg = format!("model '{}' timed out classifying a video frame", scan.label);
        let calls = imgs.iter().map(|img| {
            with_timeout(
                scan.timeout,
                scan.handle.classify_image(Arc::clone(img)),
                &timeout_msg,
            )
        });
        let results = futures::future::join_all(calls).await;
        let classified = results.iter().filter(|r| r.is_ok()).count() as u64;
        self.inner
            .metrics
            .model(scan.label)
            .scan_frames
            .fetch_add(classified, Ordering::Relaxed);
        let mut done = Vec::with_capacity(refs.len());
        let mut failure = None;
        for res in results {
            match res {
                Ok(classification) => done.push(classification),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        // Frames are only kept matched: a frame saved unmatched would read
        // as one that matched nothing, so none of the batch is saved (a
        // retry classifies it again).
        match scan.blocklist {
            Some(list) if !done.is_empty() => match self.match_blocklist(list, done).await {
                Ok(matched) => done = matched,
                Err(e) => return (Vec::new(), Some(e)),
            },
            Some(_) => {}
            None => {
                if let Err(e) = unmatched(scan.label, &done) {
                    return (Vec::new(), Some(e));
                }
            }
        }
        let out = refs
            .iter()
            .zip(done)
            .map(|(fref, c)| Sample::frame(fref.index, fref.timestamp, c))
            .collect();
        (out, failure)
    }

    /// Persist classified frames as one checkpoint; a failure is logged, not
    /// fatal (the frames are only re-done on resume).
    async fn save_checkpoint(&self, scan: &FrameScanRun<'_>, frames: &[Sample]) {
        // A run that lost its claim writes nothing more; the write is fenced
        // too, so it doesn't land once the claim is gone (taken over, or the
        // task deleted) either.
        if self.lost() {
            return;
        }
        if let Err(e) = self
            .inner
            .storage
            .append_samples(scan.task_id, scan.idx, scan.label, frames, self.fence())
            .await
        {
            tracing::warn!(task = %scan.task_id, model = %scan.label, error = %e, "frame checkpoint failed");
        }
    }

    // ------------------------- small config lookups -------------------------

    /// `label`'s done result for `output`, with what fired (see
    /// [`crate::fired`]) and the model's config revision, by the config this
    /// item runs with (its handle is pinned to one for the whole task).
    fn done_result(&self, label: &str, output: ModelOutput) -> ModelResult {
        let live = self.live();
        let mut result = crate::fired::done(live.config.models.get(label), output);
        result.config_revision = live
            .registry
            .config_revision(label)
            .as_deref()
            .map(str::to_string);
        result
    }

    /// `label`'s failed result for `error`, a failure of its own run, with
    /// its config revision in the config this item runs with.
    fn failed_result(&self, label: &str, error: TaskError) -> ModelResult {
        let mut result = ModelResult::failed(error);
        result.config_revision = self.config_revision(label).as_deref().map(str::to_string);
        result
    }

    /// The model's config revision (see
    /// [`apollo_inference::config_revision`]) in the config this handle
    /// uses; `None` when it has no worker, or its files couldn't be read.
    pub(crate) fn config_revision(&self, label: &str) -> Option<Arc<str>> {
        self.live().registry.config_revision(label)
    }

    pub(crate) fn model_cfg(&self, label: &str) -> Result<ModelConfig, EngineError> {
        self.config()
            .models
            .get(label)
            .cloned()
            .ok_or_else(|| EngineError::UnknownModel(label.to_string()))
    }

    /// Whether `output` is the kind of output model `label` gives now: text
    /// for a model that reads text, a classification (or a scan) otherwise.
    fn gives(&self, label: &str, output: &ModelOutput) -> bool {
        let Ok(model) = self.model_cfg(label) else {
            return false;
        };
        let reads_text = matches!(output, ModelOutput::Text(_));
        reads_text == (model.architecture.output() == OutputKind::Text)
    }

    fn model_timeout(&self, label: &str) -> Duration {
        let secs = self
            .config()
            .models
            .get(label)
            .map(|m| m.timeout)
            .unwrap_or(30);
        Duration::from_secs(secs as u64)
    }

    /// A gate slot at `priority`, or `None` once `cancel` is set (checked again
    /// on every cancel, so a waiting item doesn't wait for a slot to find out).
    pub(crate) async fn slot_or_cancel(
        &self, priority: i32, cancel: &AtomicBool,
    ) -> Option<GatePermit> {
        // Dropped by a cancel, the wait gives back a slot handed over.
        let slot = self.inner.gate.clone().acquire(priority);
        self.unless_cancelled(slot, cancel).await
    }

    /// `fut`'s output, or `None` (with `fut` dropped) once `cancel` is set,
    /// which is checked again on every cancel.
    async fn unless_cancelled<T>(
        &self, fut: impl Future<Output = T>, cancel: &AtomicBool,
    ) -> Option<T> {
        let mut fut = Box::pin(fut);
        loop {
            // Registered before the check, so a cancel between the two still
            // wakes this wait.
            let notified = self.inner.cancelled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if cancel.load(Ordering::SeqCst) {
                return None;
            }
            tokio::select! {
                // Both can land together; the cancel wins.
                out = &mut fut => return (!cancel.load(Ordering::SeqCst)).then_some(out),
                () = &mut notified => {}
            }
        }
    }

    /// Sleep for `duration`, or less if `cancel` is set meanwhile. Returns
    /// whether the item was cancelled.
    pub(crate) async fn sleep_or_cancel(&self, duration: Duration, cancel: &AtomicBool) -> bool {
        let sleep = tokio::time::sleep(duration);
        self.unless_cancelled(sleep, cancel).await.is_none()
    }

    /// An item's scheduling priority: the maximum `priority` among the models it
    /// targets (default 0 when none are known).
    fn item_priority(&self, item: &Item) -> i32 {
        let config = self.config();
        item.models
            .iter()
            .filter_map(|m| config.models.get(m))
            .map(|m| m.priority)
            .max()
            .unwrap_or(0)
    }

    fn strategy_for(&self, model: &ModelConfig) -> Result<StrategyConfig, EngineError> {
        let name = model.video_strategy.as_deref().ok_or_else(|| {
            EngineError::Config("video input requires the model to set video_strategy".into())
        })?;
        self.config()
            .strategies
            .get(name)
            .cloned()
            .ok_or_else(|| EngineError::Config(format!("unknown strategy '{name}'")))
    }
}

/// Whether a model already reached `Done` for this item (used to skip on resume).
fn model_done(item: &Item, label: &str) -> bool {
    matches!(
        item.results.get(label),
        Some(r) if matches!(r.state, ModelState::Done | ModelState::Skipped)
    )
}

/// Whether a model output trips a stop condition: any of `labels` scoring at or
/// above `threshold` (checked on the aggregated result for a video scan).
fn output_triggers(out: &ModelOutput, labels: &[u32], threshold: f32) -> bool {
    let class = match out {
        ModelOutput::Classification(c) => c,
        ModelOutput::Scan(scan) => &scan.aggregated,
        // No labels (validation keeps gates off models that read text).
        ModelOutput::Text(_) => return false,
    };
    apollo_media::triggered(class, labels, threshold)
}

/// Backoff before the Nth retry: 1s, 2s, 4s, 8s, … capped at 30s.
fn retry_backoff(attempt: u32) -> Duration {
    let secs = 1u64
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u64::MAX);
    Duration::from_secs(secs.min(30))
}

/// The fetchable URL of an input, if any (used as the cache's url key).
fn item_url(input: &Input) -> Option<&Url> {
    match input {
        Input::Image(u) | Input::Video(u) | Input::Audio(u) => Some(u),
        Input::Text(_) | Input::Bytes { .. } => None,
    }
}

/// The seed that places a scan's `random` uniform frames: from its task and
/// item, so a retry, a resume and every model scanning the input plan the
/// same frames (and share them), while an uploader cannot know them before the
/// task exists.
fn scan_seed(task_id: &str, idx: usize) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{task_id}:{idx}").as_bytes());
    u64::from_le_bytes(
        digest[..8]
            .try_into()
            .expect("a SHA-256 digest has 32 bytes"),
    )
}

/// The cache key of text read in an earlier step: an image's text hashes as
/// the text itself (so it shares results with the same text sent directly); a
/// video's parts as their times and texts, with its frames without text and
/// its length (which bound the segments). A video's key starts with bytes
/// that are not UTF-8, so no text sent directly can hash to it.
fn text_input_hash(text: &TextOutput, fetched: &Fetched) -> String {
    match fetched {
        Fetched::Video { info, .. } => {
            let mut key = b"\xff\xfeapollo timed text v1\n".to_vec();
            key.extend(format!("{}\n", info.duration).bytes());
            for part in &text.parts {
                key.extend(format!("{} {} {:?}\n", part.start, part.end, part.text).bytes());
            }
            key.extend(format!("blank {:?}\n", text.blank).bytes());
            blake3_hex(&key)
        }
        _ => blake3_hex(text.text.as_bytes()),
    }
}

/// Whether text read in an earlier step has anything to classify: an image's
/// text that is not blank, or a video with parts.
fn has_text(text: &TextOutput, fetched: &Fetched) -> bool {
    match fetched {
        Fetched::Video { .. } => !text.parts.is_empty(),
        _ => !text.text.trim().is_empty(),
    }
}

/// Lowercase-hex BLAKE3 of a byte slice.
fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Lowercase-hex BLAKE3 of a file, streamed so large videos are not loaded
/// into memory at once. Blocking I/O — call from `spawn_blocking`.
fn blake3_file(path: &std::path::Path) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// How a frame scan treats triggers: the model's trigger labels and threshold
/// (`[models.<l>.trigger]`), whether the strategy stops on one, and its
/// confirmation rule.
struct Trigger {
    labels: Vec<u32>,
    threshold: f32,
    /// Stop the scan on a (confirmed) trigger: the strategy's `early_exit`.
    stop: bool,
    rule: Option<Confirm>,
}

impl Trigger {
    /// `None` when the model defines no trigger labels.
    fn for_scan(strategy: &StrategyConfig, model: &ModelConfig) -> Option<Self> {
        match &model.trigger {
            Some(TriggerConfig { labels, threshold }) if !labels.is_empty() => Some(Self {
                labels: labels.clone(),
                threshold: *threshold,
                stop: strategy.early_exit,
                rule: Confirm::from_strategy(strategy),
            }),
            _ => None,
        }
    }

    /// The frame's highest trigger-label score.
    fn score(&self, frame: &Sample) -> f32 {
        apollo_media::trigger_score(&frame.classification, &self.labels)
    }

    /// Whether the frame reaches the threshold on its own.
    fn reached(&self, frame: &Sample) -> bool {
        apollo_media::triggered(&frame.classification, &self.labels, self.threshold)
    }

    /// Whether the frame needs confirming: it reaches the threshold and was not
    /// itself sampled to confirm another frame.
    fn candidate(&self, frame: &Sample) -> bool {
        self.reached(frame) && !apollo_media::confirm::is_confirmation_frame(frame.index)
    }

    fn flagging(&self) -> aggregate::Flagging<'_> {
        aggregate::Flagging {
            labels: &self.labels,
            threshold: self.threshold,
            rule: self.rule,
        }
    }
}

fn frame_ref(frame: &Sample) -> FrameRef {
    FrameRef {
        index: frame.index,
        timestamp: frame.start,
        keyframe: false,
    }
}

fn frame_requests(refs: &[FrameRef]) -> Vec<FrameRequest> {
    refs.iter()
        .map(|f| FrameRequest {
            timestamp: f.timestamp,
            keyframe: f.keyframe,
        })
        .collect()
}

/// Bound a single classification (or read) future by `timeout`; an elapse
/// becomes a `Timeout` error carrying `on_timeout`.
async fn with_timeout<T>(
    timeout: Duration, fut: impl std::future::Future<Output = Result<T, EngineError>>,
    on_timeout: &str,
) -> Result<T, EngineError> {
    match tokio::time::timeout(timeout, fut).await {
        Ok(result) => result,
        Err(_) => Err(EngineError::Timeout(on_timeout.to_string())),
    }
}

/// Refuse `classifications` from a run of model `label` that matches no
/// database list, should any carry hashes left for one: they came from a
/// worker built for a database list, and passing them on would read as
/// matching nothing. The run's worker and config come from one snapshot, so
/// this doesn't happen; if it does, the model fails as unavailable (and is
/// tried again) rather than answer.
fn unmatched(label: &str, classifications: &[Classification]) -> Result<(), EngineError> {
    if classifications.iter().any(|c| !c.match_hashes.is_empty()) {
        return Err(EngineError::ModelUnavailable(format!(
            "model '{label}' gave hashes for a database blocklist, but this run matches none \
             (its config changed while it ran)"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_left_for_a_database_list_are_never_passed_on_unmatched() {
        let clear = Classification::default();
        assert!(unmatched("hash", std::slice::from_ref(&clear)).is_ok());
        let left = Classification {
            match_hashes: vec![[1, 2, 3, 4]],
            ..Classification::default()
        };
        let err = unmatched("hash", &[clear, left]).unwrap_err();
        assert!(
            matches!(err, EngineError::ModelUnavailable(ref m) if m.contains("model 'hash'")),
            "{err:?}"
        );
    }

    #[test]
    fn read_text_is_cached_by_the_text() {
        let still = Fetched::Image(StillImage::new(photo(4, 4)));
        // An image's text keys like the same text sent directly.
        assert_eq!(
            text_input_hash(&TextOutput::still("hello"), &still),
            blake3_hex(b"hello")
        );
        // A video's parts key with their times and the video's length.
        let parts = TextOutput::from_frames([(1.0, "hello"), (2.0, "hello"), (5.0, "bye")]);
        let video = |duration: f64| {
            let info = VideoInfo {
                duration,
                start_time: 0.0,
                fps: 25.0,
                frame_count: None,
                width: 64,
                height: 48,
            };
            Fetched::Video {
                _media: LocalMedia::adopt(std::env::temp_dir().join("apollo-unused.mp4")),
                share: Arc::new(VideoShare::new("unused.mp4".into(), info.clone())),
                info,
            }
        };
        let a = text_input_hash(&parts, &video(10.0));
        assert_ne!(a, blake3_hex(parts.text.as_bytes()));
        assert_ne!(a, text_input_hash(&parts, &video(20.0)));
        let moved = TextOutput::from_frames([(1.0, "hello"), (3.0, "hello"), (5.0, "bye")]);
        assert_ne!(a, text_input_hash(&moved, &video(10.0)));
        // Frames without text bound the segments, so they are part of the key.
        let gap =
            TextOutput::from_frames([(1.0, "hello"), (2.0, "hello"), (3.0, ""), (5.0, "bye")]);
        assert_ne!(a, text_input_hash(&gap, &video(10.0)));
        // Nothing to classify: blank text, a video with no parts.
        assert!(!has_text(&TextOutput::still(" \n"), &still));
        assert!(has_text(&TextOutput::still("hi"), &still));
        assert!(!has_text(
            &TextOutput::from_frames([(0.0, "")]),
            &video(10.0)
        ));
    }

    #[test]
    fn a_scan_seed_is_fixed_per_task_and_item() {
        assert_eq!(scan_seed("t-1", 0), scan_seed("t-1", 0));
        assert_ne!(scan_seed("t-1", 0), scan_seed("t-1", 1));
        assert_ne!(scan_seed("t-1", 0), scan_seed("t-2", 0));
    }

    fn photo(width: u32, height: u32) -> DecodedImage {
        DecodedImage {
            width,
            height,
            data: (0..width * height * 3).map(|i| (i % 251) as u8).collect(),
        }
    }

    fn shape(size: u32, resize_ahead: bool) -> InputShape {
        InputShape { size, resize_ahead }
    }

    #[tokio::test]
    async fn models_that_resize_get_one_shared_copy_per_size() {
        let still = StillImage::new(photo(90, 60));
        let (a, b) = tokio::join!(
            still.input_for(shape(16, true)),
            still.input_for(shape(16, true))
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!(Arc::ptr_eq(&a, &b), "concurrent models share one resize");
        assert_eq!((a.width, a.height), (16, 16));
        let expected = apollo_inference::resize_to_input(&still.full, 16).unwrap();
        assert_eq!(a.data, expected.data);

        let again = still.input_for(shape(16, true)).await.unwrap();
        assert!(Arc::ptr_eq(&a, &again), "later steps reuse it");
        let other = still.input_for(shape(8, true)).await.unwrap();
        assert_eq!((other.width, other.height), (8, 8));
    }

    #[tokio::test]
    async fn the_full_image_when_resizing_is_not_wanted_or_needed() {
        let still = StillImage::new(photo(90, 60));
        // A model that reads the full image (pdq).
        let full = still.input_for(shape(512, false)).await.unwrap();
        assert!(Arc::ptr_eq(&full, &still.full));

        // Already the model's size: nothing to resize.
        let square = StillImage::new(photo(16, 16));
        let same = square.input_for(shape(16, true)).await.unwrap();
        assert!(Arc::ptr_eq(&same, &square.full));
    }

    async fn engine_with_cache_ttl(dir: &tempfile::TempDir, ttl: Option<u64>) -> Engine {
        let ttl = ttl.map(|t| format!("ttl_secs = {t}\n")).unwrap_or_default();
        let mut config = apollo_config::load::from_str(&format!("[cache]\n{ttl}")).unwrap();
        config.database = apollo_config::DatabaseConfig {
            sqlite: Some(apollo_config::SqliteConfig {
                path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let storage = apollo_storage::open(&config.database).await.unwrap();
        Engine::new(Arc::new(config), storage, None)
    }

    #[tokio::test]
    async fn a_cache_ttl_of_u64_max_keeps_every_entry_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_with_cache_ttl(&dir, Some(u64::MAX)).await;
        let now = crate::queue::now_unix();
        assert!(engine.cache_fresh_after() < now - 365 * 86_400);
    }

    #[tokio::test]
    async fn a_cache_ttl_counts_back_from_now() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_with_cache_ttl(&dir, Some(3_600)).await;
        let before = crate::queue::now_unix();
        let fresh_after = engine.cache_fresh_after();
        let after = crate::queue::now_unix();
        assert!((before - 3_600..=after - 3_600).contains(&fresh_after));
    }

    #[tokio::test]
    async fn no_cache_ttl_means_no_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_with_cache_ttl(&dir, None).await;
        assert_eq!(engine.cache_fresh_after(), 0);
    }
}
