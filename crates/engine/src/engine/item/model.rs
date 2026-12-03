//! Running one model on an item: from the cache or its worker, and storing its
//! result.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use apollo_config::ModelConfig;
use apollo_domain::{
    Classification, Item, Modality, ModelOutput, ModelResult, OutputKind, TaskError, TextOutput,
};
use apollo_inference::ModelConfigExt;

use super::fetched::{Fetched, has_text, text_input_hash};
use super::model_run::ModelRun;
use super::set_outcome::SetOutcome;
use crate::Engine;
use crate::engine::scan::FrameScanRun;
use crate::error::EngineError;
use crate::ext::ModelResultExt;
use crate::worker::{InputShape, ModelHandle};

/// How long to wait for a cold model to download and load. Separate from (and
/// much longer than) the per-classification `timeout`, which only starts once
/// the weights are resident.
const MODEL_LOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

impl Engine {
    /// Run one model of a parallel set or pipeline step: content-cache fast
    /// path, else run it, cache its output, and persist the result. Runs
    /// concurrently with the set's (or step's) other models.
    pub(super) async fn run_set_model(&self, ctx: &ModelRun<'_>, label: &str) -> SetOutcome {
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
    pub(super) async fn store_result(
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

    /// The worker of model `label`, once its weights are loaded, the
    /// model's input shape, and the model's config in the snapshot the worker
    /// was taken from: what the worker was built with, whatever a reload
    /// changes while it loads. A cold model may download and load for up to
    /// [`MODEL_LOAD_TIMEOUT`] before the per-classification clock starts, so
    /// first use is not reported as a timeout.
    pub(super) async fn loaded(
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
                if model.read_size(w, h).is_none() {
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
                        c = list
                            .match_hashes(vec![c])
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

    /// `label`'s done result for `output`, with what fired (see
    /// [`ModelResultExt::done_by`]) and the model's config revision, by the config this
    /// item runs with (its handle is pinned to one for the whole task).
    pub(super) fn done_result(&self, label: &str, output: ModelOutput) -> ModelResult {
        let live = self.live();
        let mut result = ModelResult::done_by(live.config.models.get(label), output);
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
    /// [`ModelConfigExt::config_revision`]) in the config this handle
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
    pub(super) fn gives(&self, label: &str, output: &ModelOutput) -> bool {
        let Ok(model) = self.model_cfg(label) else {
            return false;
        };
        let reads_text = matches!(output, ModelOutput::Text(_));
        reads_text == (model.architecture.output() == OutputKind::Text)
    }

    pub(super) fn model_timeout(&self, label: &str) -> Duration {
        let secs = self
            .config()
            .models
            .get(label)
            .map(|m| m.timeout)
            .unwrap_or(30);
        Duration::from_secs(secs as u64)
    }
}

/// Bound a single classification (or read) future by `timeout`; an elapse
/// becomes a `Timeout` error carrying `on_timeout`.
pub(in crate::engine) async fn with_timeout<T>(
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
pub(in crate::engine) fn unmatched(
    label: &str, classifications: &[Classification],
) -> Result<(), EngineError> {
    if classifications.iter().any(|c| !c.match_hashes.is_empty()) {
        return Err(EngineError::ModelUnavailable(format!(
            "model '{label}' gave hashes for a database blocklist, but this run matches none \
             (its config changed while it ran)"
        )));
    }
    Ok(())
}
