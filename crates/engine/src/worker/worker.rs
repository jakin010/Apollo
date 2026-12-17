use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use crossbeam_channel::{Receiver, RecvTimeoutError};

use apollo_domain::{DecodedImage, Label, SystemTimeExt};
use apollo_inference::LoadedModel;

use super::job::{Job, Payload, RunReply};
use super::output::Output;
use super::{InputShape, Loader, WorkerSpec};
use crate::error::EngineError;
use crate::ext::AnyExt;

/// Live counters a worker keeps for `apollo status`.
#[derive(Default)]
pub(super) struct WorkerStats {
    pub(super) loaded: AtomicBool,
    /// A pinned model's first load has been tried, whether it loaded or not;
    /// set from the start for a model that isn't pinned.
    pub(super) preload_attempted: AtomicBool,
    /// Input size of the loaded model (0 until first loaded).
    pub(super) input_size: AtomicU32,
    /// Times the weights were loaded (reloads after idle unload count again).
    pub(super) loads: AtomicU64,
    /// Images classified successfully.
    pub(super) classified: AtomicU64,
    /// Unix milliseconds of the last classification (0 = never).
    pub(super) last_used_ms: AtomicU64,
    /// The labels of the first successful load, set before its reply. A
    /// worker's loader never changes, so neither do they.
    pub(super) labels: OnceLock<Vec<Label>>,
}

pub(super) struct Worker {
    spec: WorkerSpec,
    loader: Loader,
    model: Option<LoadedModel>,
    stats: Arc<WorkerStats>,
}

impl Worker {
    pub(super) fn new(spec: WorkerSpec, loader: Loader, stats: Arc<WorkerStats>) -> Self {
        Self {
            spec,
            loader,
            model: None,
            stats,
        }
    }

    /// Drop the resident model (idle unload or after a panic).
    fn unload(&mut self) -> bool {
        self.stats.loaded.store(false, Ordering::Relaxed);
        self.model.take().is_some()
    }

    pub(super) fn run(mut self, rx: &Receiver<Job>) {
        if self.spec.keep_in_memory {
            if let Err(e) = self.ensure_loaded() {
                tracing::warn!(model = %self.spec.name, error = %e, "preload failed; will retry on first use");
            }
            self.stats.preload_attempted.store(true, Ordering::SeqCst);
            self.spec.preloaded.notify_waiters();
        }
        loop {
            match rx.recv_timeout(self.spec.idle()) {
                Ok(Job::Load { reply }) => {
                    let _ = reply.send(self.ensure_loaded());
                }
                // Its caller gave up (timed out or cancelled): a forward pass
                // would only hold up its retry.
                Ok(Job::Run { reply, .. }) if reply.is_closed() => {}
                Ok(Job::Run { input, reply }) => match self.ensure_loaded() {
                    Ok(_) => self.run_batch(input, reply, rx),
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                },
                // Idle: drop resident weights unless pinned.
                Err(RecvTimeoutError::Timeout) => {
                    if !self.spec.keep_in_memory && self.unload() {
                        tracing::debug!(model = %self.spec.name, "unloaded idle model");
                    }
                }
                // All handles dropped (engine shutting down).
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    /// Load the model if it is not resident and return its input shape. A
    /// failure (or panic) leaves it unloaded, so the next job tries again.
    fn ensure_loaded(&mut self) -> Result<InputShape, EngineError> {
        if let Some(model) = &self.model {
            return Ok(InputShape::from(model));
        }
        let load_started = std::time::Instant::now();
        match catch_unwind(AssertUnwindSafe(|| (self.loader)())) {
            Ok(Ok(m)) => {
                // Warm up with a tiny input: the first forward pass compiles GPU
                // kernels / allocates buffers and can take seconds, which would
                // otherwise eat into the first real request's timeout.
                let started = std::time::Instant::now();
                match catch_unwind(AssertUnwindSafe(|| m.warm_up())) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::warn!(model = %self.spec.name, error = %e, "warm-up inference failed");
                    }
                    Err(panic) => {
                        return Err(EngineError::ModelUnavailable(format!(
                            "model panicked during warm-up: {}",
                            panic.panic_message()
                        )));
                    }
                }
                tracing::info!(
                    model = %self.spec.name,
                    warmup_ms = started.elapsed().as_millis() as u64,
                    "model loaded"
                );
                let shape = InputShape::from(&m);
                self.stats.labels.get_or_init(|| m.labels().to_vec());
                self.model = Some(m);
                self.stats.input_size.store(shape.size, Ordering::Relaxed);
                self.stats.loads.fetch_add(1, Ordering::Relaxed);
                self.stats.loaded.store(true, Ordering::Relaxed);
                let metrics = &self.spec.metrics;
                metrics.loads.fetch_add(1, Ordering::Relaxed);
                metrics
                    .load_seconds
                    .observe_duration(load_started.elapsed());
                Ok(shape)
            }
            Ok(Err(e)) => Err(EngineError::ModelUnavailable(format!(
                "model '{}' failed to load: {e}",
                self.spec.name
            ))),
            Err(panic) => Err(EngineError::ModelUnavailable(format!(
                "model load panicked: {}",
                panic.panic_message()
            ))),
        }
    }

    /// Merge `first` plus whatever else is queued (up to the batch size) into one
    /// batch, then fan the per-input results back to each caller. Load
    /// requests found while draining are answered immediately (the model is
    /// resident). An input of the wrong kind for the model (text for an image
    /// model, or the reverse) fails on its own.
    fn run_batch(&mut self, first: Payload, first_reply: RunReply, rx: &Receiver<Job>) {
        // A model that reads text reads one image at a time anyway: batching
        // would only hold each reply (and the caller's timeout) until the
        // whole batch was read, and fail it with any other image's error.
        let batch = match self.model {
            Some(LoadedModel::ImageToText(_)) => 1,
            _ => self.spec.batch.max(1),
        };
        let mut jobs = Vec::with_capacity(batch);
        jobs.push((first, first_reply));
        while jobs.len() < batch {
            match rx.try_recv() {
                Ok(Job::Run { reply, .. }) if reply.is_closed() => {}
                Ok(Job::Run { input, reply }) => jobs.push((input, reply)),
                Ok(Job::Load { reply }) => {
                    let _ = reply.send(self.ensure_loaded());
                }
                Err(_) => break,
            }
        }

        // Loading the model may have outlasted the first caller.
        jobs.retain(|(_, reply)| !reply.is_closed());
        if jobs.is_empty() {
            return;
        }
        let Some(model) = self.model.as_ref() else {
            for (_, reply) in jobs {
                let _ = reply.send(Err(EngineError::ModelUnavailable(
                    "model is not loaded".into(),
                )));
            }
            return;
        };
        let wrong_kind = |reply: RunReply, what: &str| {
            let _ = reply.send(Err(EngineError::Incompatible(format!(
                "model '{}' does not take {what}",
                self.spec.name
            ))));
        };
        let mut replies = Vec::with_capacity(jobs.len());
        let mut images = Vec::new();
        let mut take_images = |jobs: Vec<(Payload, RunReply)>| {
            for (input, reply) in jobs {
                match input {
                    Payload::Image(img) => {
                        images.push(img);
                        replies.push(reply);
                    }
                    Payload::Text(_) => wrong_kind(reply, "text"),
                }
            }
        };
        let outcome = match model {
            LoadedModel::Image(m) => {
                take_images(jobs);
                if images.is_empty() {
                    return;
                }
                let views: Vec<&DecodedImage> =
                    images.iter().map(std::convert::AsRef::as_ref).collect();
                self.timed(views.len(), || {
                    m.classify(&views)
                        .map(|cs| cs.into_iter().map(Output::Classification).collect())
                })
            }
            LoadedModel::ImageToText(m) => {
                take_images(jobs);
                if images.is_empty() {
                    return;
                }
                let views: Vec<&DecodedImage> =
                    images.iter().map(std::convert::AsRef::as_ref).collect();
                self.timed(views.len(), || {
                    m.read(&views)
                        .map(|texts| texts.into_iter().map(Output::Text).collect())
                })
            }
            LoadedModel::Text(m) => {
                let mut texts = Vec::with_capacity(jobs.len());
                for (input, reply) in jobs {
                    match input {
                        Payload::Text(t) => {
                            texts.push(t);
                            replies.push(reply);
                        }
                        Payload::Image(_) => wrong_kind(reply, "images"),
                    }
                }
                if texts.is_empty() {
                    return;
                }
                let views: Vec<&str> = texts.iter().map(std::convert::AsRef::as_ref).collect();
                self.timed(views.len(), || {
                    m.classify(&views)
                        .map(|cs| cs.into_iter().map(Output::Classification).collect())
                })
            }
        };
        self.deliver(outcome, replies);
    }

    /// Run one batch of `n` inputs, timed and with panics caught.
    fn timed(&self, n: usize, f: impl FnOnce() -> BatchResult) -> std::thread::Result<BatchResult> {
        let metrics = &self.spec.metrics;
        metrics.batch_size.observe(n as f64);
        let started = std::time::Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(f));
        metrics.batch_seconds.observe_duration(started.elapsed());
        outcome
    }

    /// Hand each caller its result, or the batch's error.
    fn deliver(&mut self, outcome: std::thread::Result<BatchResult>, replies: Vec<RunReply>) {
        let metrics = Arc::clone(&self.spec.metrics);
        let err = match outcome {
            // A non-finite score means the forward pass went wrong (e.g. a GPU
            // fault); never hand such a result on — it would be stored and break
            // reads of the task. Failing the batch lets the scheduler retry it.
            Ok(Ok(results)) if results.iter().any(Output::has_non_finite) => {
                tracing::warn!(model = %self.spec.name, "model produced non-finite scores; batch failed");
                "model produced non-finite scores".to_string()
            }
            Ok(Ok(results)) if results.len() == replies.len() => {
                let now_ms = SystemTime::now().unix_millis();
                self.stats
                    .classified
                    .fetch_add(results.len() as u64, Ordering::Relaxed);
                metrics
                    .inferences
                    .fetch_add(results.len() as u64, Ordering::Relaxed);
                self.stats.last_used_ms.store(now_ms, Ordering::Relaxed);
                for (reply, c) in replies.into_iter().zip(results) {
                    let _ = reply.send(Ok(c));
                }
                return;
            }
            Ok(Ok(results)) => format!(
                "model returned {} results for {} inputs",
                results.len(),
                replies.len()
            ),
            Ok(Err(e)) => e.to_string(),
            Err(panic) => {
                // The model may be in a broken state after a panic: drop it so
                // the next job reloads it fresh.
                self.unload();
                let msg = panic.panic_message();
                tracing::error!(model = %self.spec.name, panic = %msg, "model panicked; unloaded");
                format!("model panicked: {msg}")
            }
        };
        metrics
            .failures
            .fetch_add(replies.len() as u64, Ordering::Relaxed);
        for reply in replies {
            let _ = reply.send(Err(EngineError::Inference(err.clone())));
        }
    }
}

/// What a batch gave: an output per input, or the error.
type BatchResult = Result<Vec<Output>, apollo_inference::InferenceError>;
