use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use candle_core::Device;
use crossbeam_channel::{Receiver, RecvTimeoutError};

use apollo_domain::cancel::CancelToken;
use apollo_domain::{DecodedImage, Label, SystemTimeExt};
use apollo_inference::{InferenceError, LoadedModel};

use super::job::{Job, LoadReply, Payload, RunReply};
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
    /// Inputs run successfully.
    pub(super) classified: AtomicU64,
    /// Unix milliseconds of the last run (0 = never).
    pub(super) last_used_ms: AtomicU64,
    /// The labels of the first successful load, set before its reply. A
    /// worker's loader never changes, so neither do they.
    pub(super) labels: OnceLock<Vec<Label>>,
}

/// A caller waiting for its input's result.
struct Waiter {
    reply: RunReply,
    cancel: CancelToken,
}

impl Waiter {
    /// The caller gave up (timed out or dropped the call), or its run was
    /// cancelled.
    fn gone(&self) -> bool {
        self.reply.is_closed() || self.cancel.is_cancelled()
    }

    /// Answer the caller; a caller whose run was cancelled is told so,
    /// whatever the model gave.
    fn send(self, result: Result<Output, EngineError>) {
        let result = if self.cancel.is_cancelled() {
            Err(EngineError::Cancelled)
        } else {
            result
        };
        let _ = self.reply.send(result);
    }

    /// The token a batch runs with: its one job's, so the model stops between
    /// bands or windows when it fires. A batch merged from several jobs has
    /// several tokens and runs to its end; each fired job is answered as
    /// cancelled.
    fn batch_token(waiters: &[Waiter]) -> CancelToken {
        match waiters {
            [one] => one.cancel.clone(),
            _ => CancelToken::new(),
        }
    }
}

pub(super) struct Worker {
    spec: WorkerSpec,
    device: Device,
    loader: Loader,
    model: Option<LoadedModel>,
    stats: Arc<WorkerStats>,
}

impl Worker {
    pub(super) fn new(
        spec: WorkerSpec, device: Device, loader: Loader, stats: Arc<WorkerStats>,
    ) -> Self {
        Self {
            spec,
            device,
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
        if self.spec.preloads() {
            if let Err(e) = self.ensure_loaded() {
                tracing::warn!(model = %self.spec.name, error = %e, "preload failed; will retry on first use");
            }
            self.stats.preload_attempted.store(true, Ordering::SeqCst);
            self.spec.preloaded.notify_waiters();
        }
        loop {
            match rx.recv_timeout(self.spec.idle()) {
                Ok(Job::Load { cancel, reply }) => self.answer_load(&cancel, reply),
                Ok(Job::Run {
                    input,
                    cancel,
                    reply,
                }) => {
                    let waiter = Waiter { reply, cancel };
                    // A forward pass for a caller that is gone would only
                    // hold up the others.
                    if waiter.gone() {
                        waiter.send(Err(EngineError::Cancelled));
                        continue;
                    }
                    match self.ensure_loaded() {
                        Ok(_) => self.run_batch(input, waiter, rx),
                        Err(e) => waiter.send(Err(e)),
                    }
                }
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

    /// Answer a load request, unless its run was cancelled before it began.
    fn answer_load(&mut self, cancel: &CancelToken, reply: LoadReply) {
        let result = if cancel.is_cancelled() {
            Err(EngineError::Cancelled)
        } else {
            self.ensure_loaded()
        };
        let _ = reply.send(result);
    }

    /// Load the model if it is not resident and return its input shape. A
    /// failure (or panic) leaves it unloaded, so the next job tries again.
    fn ensure_loaded(&mut self) -> Result<InputShape, EngineError> {
        if let Some(model) = &self.model {
            return Ok(InputShape::from(model));
        }
        let load_started = std::time::Instant::now();
        match catch_unwind(AssertUnwindSafe(|| (self.loader)(&self.device))) {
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

    /// Merge `first` plus whatever else is queued (up to the batch size) into
    /// one batch, then fan the per-input results back to each caller. Load
    /// requests found while draining are answered immediately (the model is
    /// resident). An input of the wrong kind for the model (text for an image
    /// model, or the reverse) fails on its own.
    fn run_batch(&mut self, first: Payload, first_waiter: Waiter, rx: &Receiver<Job>) {
        // A model that reads text reads one image at a time anyway: batching
        // would only hold each reply (and the caller's timeout) until the
        // whole batch was read, and fail it with any other image's error.
        let batch = match self.model {
            Some(LoadedModel::ImageToText(_)) => 1,
            _ => self.spec.batch.max(1),
        };
        let mut jobs = Vec::with_capacity(batch);
        jobs.push((first, first_waiter));
        while jobs.len() < batch {
            match rx.try_recv() {
                Ok(Job::Run {
                    input,
                    cancel,
                    reply,
                }) => {
                    let waiter = Waiter { reply, cancel };
                    if waiter.gone() {
                        waiter.send(Err(EngineError::Cancelled));
                    } else {
                        jobs.push((input, waiter));
                    }
                }
                Ok(Job::Load { cancel, reply }) => self.answer_load(&cancel, reply),
                Err(_) => break,
            }
        }

        // Loading the model may have outlasted the first caller, or its run.
        let (gone, jobs): (Vec<_>, Vec<_>) =
            jobs.into_iter().partition(|(_, waiter)| waiter.gone());
        for (_, waiter) in gone {
            waiter.send(Err(EngineError::Cancelled));
        }
        if jobs.is_empty() {
            return;
        }
        let Some(model) = self.model.as_ref() else {
            for (_, waiter) in jobs {
                waiter.send(Err(EngineError::ModelUnavailable(
                    "model is not loaded".into(),
                )));
            }
            return;
        };
        let wrong_kind = |waiter: Waiter, what: &str| {
            waiter.send(Err(EngineError::Incompatible(format!(
                "model '{}' does not take {what}",
                self.spec.name
            ))));
        };
        let mut waiters = Vec::with_capacity(jobs.len());
        let mut images = Vec::new();
        let mut texts = Vec::new();
        let takes_text = matches!(model, LoadedModel::Text(_));
        for (input, waiter) in jobs {
            match (input, takes_text) {
                (Payload::Image(image), false) => {
                    images.push(image);
                    waiters.push(waiter);
                }
                (Payload::Text(text), true) => {
                    texts.push(text);
                    waiters.push(waiter);
                }
                (Payload::Text(_), false) => wrong_kind(waiter, "text"),
                (Payload::Image(_), true) => wrong_kind(waiter, "images"),
            }
        }
        if waiters.is_empty() {
            return;
        }
        let cancel = Waiter::batch_token(&waiters);
        let image_views: Vec<&DecodedImage> =
            images.iter().map(std::convert::AsRef::as_ref).collect();
        let outcome = match model {
            LoadedModel::Image(m) => self.timed(waiters.len(), || {
                m.classify(&image_views)
                    .map(|cs| cs.into_iter().map(Output::Classification).collect())
            }),
            LoadedModel::ImageToText(m) => self.timed(waiters.len(), || {
                m.read_cancellable(&image_views, &cancel)
                    .map(|texts| texts.into_iter().map(Output::Text).collect())
            }),
            LoadedModel::Text(m) => {
                let views: Vec<&str> = texts.iter().map(std::convert::AsRef::as_ref).collect();
                self.timed(waiters.len(), || {
                    m.classify_cancellable(&views, &cancel)
                        .map(|cs| cs.into_iter().map(Output::Classification).collect())
                })
            }
        };
        self.deliver(outcome, waiters);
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
    fn deliver(&mut self, outcome: std::thread::Result<BatchResult>, waiters: Vec<Waiter>) {
        let metrics = Arc::clone(&self.spec.metrics);
        // `None` when the run was cancelled.
        let failure = match outcome {
            // A non-finite score means the forward pass went wrong (e.g. a GPU
            // fault); never hand such a result on — it would be stored and break
            // reads of the task. Failing the batch lets the scheduler retry it.
            Ok(Ok(results)) if results.iter().any(Output::has_non_finite) => {
                tracing::warn!(model = %self.spec.name, "model produced non-finite scores; batch failed");
                Some("model produced non-finite scores".to_string())
            }
            Ok(Ok(results)) if results.len() == waiters.len() => {
                let now_ms = SystemTime::now().unix_millis();
                self.stats
                    .classified
                    .fetch_add(results.len() as u64, Ordering::Relaxed);
                metrics
                    .inferences
                    .fetch_add(results.len() as u64, Ordering::Relaxed);
                self.stats.last_used_ms.store(now_ms, Ordering::Relaxed);
                for (waiter, output) in waiters.into_iter().zip(results) {
                    waiter.send(Ok(output));
                }
                return;
            }
            Ok(Ok(results)) => Some(format!(
                "model returned {} results for {} inputs",
                results.len(),
                waiters.len()
            )),
            // Stopped between bands or windows: nothing went wrong.
            Ok(Err(InferenceError::Cancelled)) => None,
            Ok(Err(e)) => Some(e.to_string()),
            Err(panic) => {
                // The model may be in a broken state after a panic: drop it so
                // the next job reloads it fresh.
                self.unload();
                let msg = panic.panic_message();
                tracing::error!(model = %self.spec.name, panic = %msg, "model panicked; unloaded");
                Some(format!("model panicked: {msg}"))
            }
        };
        if failure.is_some() {
            metrics
                .failures
                .fetch_add(waiters.len() as u64, Ordering::Relaxed);
        }
        for waiter in waiters {
            let error = failure
                .clone()
                .map_or(EngineError::Cancelled, EngineError::Inference);
            waiter.send(Err(error));
        }
    }
}

/// What a batch gave: an output per input, or the error.
type BatchResult = Result<Vec<Output>, InferenceError>;
