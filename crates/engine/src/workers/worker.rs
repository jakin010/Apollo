use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use candle_core::Device;
use crossbeam_channel::{Receiver, RecvTimeoutError};

use apollo_domain::cancel::CancelToken;
use apollo_domain::{DecodedImage, Label, SystemTimeExt};
use apollo_inference::{DeviceNumerics, InferenceError, LoadedModel};

use super::job::{Job, LoadReply, Payload, RunReply};
use super::output::Output;
use super::{InputShape, Loader, WorkerSpec};
use crate::error::{EngineError, MachineFault};
use crate::ext::AnyExt;
use crate::metrics::ModelDevice;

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
    /// The [`LoadedModel::known_labels`] of the latest successful load, set
    /// before its reply. A repo without a fixed revision can give a later load
    /// other ones.
    pub(super) labels: Mutex<Option<Vec<Label>>>,
    /// Times the worker synchronized its Metal device after dropping a model.
    pub(super) synchronizes: AtomicU64,
    /// The device the worker has open.
    pub(super) device: ModelDevice,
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

    /// Drop the resident model (idle unload, or the worker stopping when a
    /// reload replaced it). On Metal the device is synchronized after the
    /// drop: candle keeps a dropped tensor's buffer in its pool until then.
    fn unload(&mut self) -> bool {
        self.stats.loaded.store(false, Ordering::Relaxed);
        let Some(model) = self.model.take() else {
            return false;
        };
        drop(model);
        self.synchronize();
        true
    }

    fn synchronize(&self) {
        if !self.device.is_metal() {
            return;
        }
        match self.device.synchronize() {
            Ok(()) => {
                self.stats.synchronizes.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!(model = %self.spec.name, error = %e, "synchronizing the Metal device after a model drop failed");
            }
        }
    }

    /// After a panic inside the model: drop it, since it may be broken, and
    /// on Metal replace the device too, so the next load starts on a fresh
    /// one. If no new device opens, the worker keeps the old one.
    fn recover_from_panic(&mut self) {
        self.stats.loaded.store(false, Ordering::Relaxed);
        drop(self.model.take());
        if !self.device.is_metal() {
            return;
        }
        // The old device's pool still holds the dropped model's buffers.
        self.synchronize();
        match self
            .spec
            .device
            .open(&self.spec.name, self.spec.architecture)
        {
            Ok(device) => {
                self.stats.device.set(self.spec.device.spec, &device);
                self.device = device;
                tracing::warn!(model = %self.spec.name, "opened a new Metal device after a panic");
            }
            Err(e) => {
                tracing::error!(model = %self.spec.name, error = %e, "no new Metal device opened after a panic; keeping the old one");
            }
        }
    }

    /// The load error of a warm-up that failed on Metal, naming the Metal
    /// language version and the macOS build, which decide whether the
    /// kernels compile.
    fn metal_warm_up_error(&self, what: &str, fault: MachineFault) -> EngineError {
        let numerics = DeviceNumerics::from(&self.device);
        EngineError::model_fault(
            format!(
                "model '{}' {what} on Metal (Metal language {}, macOS build {})",
                self.spec.name,
                numerics.metal_language_version().unwrap_or("unknown"),
                numerics.macos_build().unwrap_or("unknown"),
            ),
            fault,
        )
    }

    pub(super) fn run(mut self, rx: &Receiver<Job>) {
        set_user_interactive_qos();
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
                    keeps_every_score,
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
                        Ok(_) => self.run_batch((input, keeps_every_score), waiter, rx),
                        Err(e) => waiter.send(Err(e)),
                    }
                }
                // Idle: drop resident weights unless pinned.
                Err(RecvTimeoutError::Timeout) => {
                    if !self.spec.keep_in_memory && self.unload() {
                        tracing::debug!(model = %self.spec.name, "unloaded idle model");
                    }
                }
                // All handles dropped (a reload replaced the worker, or the
                // engine is shutting down).
                Err(RecvTimeoutError::Disconnected) => {
                    self.unload();
                    break;
                }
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
        let m = match catch_unwind(AssertUnwindSafe(|| (self.loader)(&self.device))) {
            Ok(Ok(m)) => m,
            Ok(Err(e)) => {
                return Err(EngineError::model_fault(
                    format!("model '{}' failed to load: {e}", self.spec.name),
                    MachineFault::from_inference(&e).unwrap_or(MachineFault::Load),
                ));
            }
            Err(panic) => {
                self.recover_from_panic();
                return Err(EngineError::model_fault(
                    format!("model load panicked: {}", panic.panic_message()),
                    MachineFault::Panic,
                ));
            }
        };
        // Warm up with a tiny input: the first forward pass compiles GPU
        // kernels / allocates buffers and can take seconds, which would
        // otherwise eat into the first real request's timeout. On Metal a
        // failed warm-up fails the load: a kernel that doesn't compile now
        // fails every later run.
        let started = std::time::Instant::now();
        match catch_unwind(AssertUnwindSafe(|| m.warm_up())) {
            Ok(Ok(())) => {}
            Ok(Err(e)) if self.device.is_metal() => {
                drop(m);
                self.synchronize();
                return Err(self.metal_warm_up_error(
                    &format!("failed its warm-up: {e}"),
                    MachineFault::from_inference(&e).unwrap_or(MachineFault::Load),
                ));
            }
            Ok(Err(e)) => {
                tracing::warn!(model = %self.spec.name, error = %e, "warm-up inference failed");
            }
            Err(panic) => {
                drop(m);
                let message = panic.panic_message();
                let error = if self.device.is_metal() {
                    self.metal_warm_up_error(
                        &format!("panicked during its warm-up: {message}"),
                        MachineFault::Panic,
                    )
                } else {
                    EngineError::model_fault(
                        format!("model panicked during warm-up: {message}"),
                        MachineFault::Panic,
                    )
                };
                self.recover_from_panic();
                return Err(error);
            }
        }
        tracing::info!(
            model = %self.spec.name,
            warmup_ms = started.elapsed().as_millis() as u64,
            "model loaded"
        );
        let shape = InputShape::from(&m);
        *self
            .stats
            .labels
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = m.known_labels().map(<[Label]>::to_vec);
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

    /// Merge `first` plus whatever else is queued (up to the batch size) into
    /// one batch, then fan the per-input results back to each caller. Load
    /// requests found while draining are answered immediately (the model is
    /// resident). An input of the wrong kind for the model (text for an image
    /// model, or the reverse) fails on its own. Each input comes with
    /// whether its caller keeps every score; the batch still runs as one
    /// forward pass, and a batch where no input does runs as `classify`.
    fn run_batch(&mut self, first: (Payload, bool), first_waiter: Waiter, rx: &Receiver<Job>) {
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
                    keeps_every_score,
                    cancel,
                    reply,
                }) => {
                    let waiter = Waiter { reply, cancel };
                    if waiter.gone() {
                        waiter.send(Err(EngineError::Cancelled));
                    } else {
                        jobs.push(((input, keeps_every_score), waiter));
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
                waiter.send(Err(EngineError::model_fault(
                    "model is not loaded",
                    MachineFault::Load,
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
        let mut keeps_every_score = Vec::new();
        let mut texts = Vec::new();
        let takes_text = matches!(model, LoadedModel::Text(_));
        for ((input, keeps), waiter) in jobs {
            match (input, takes_text) {
                (Payload::Image(image), false) => {
                    images.push(image);
                    keeps_every_score.push(keeps);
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
                // Without a flagged input the batch runs exactly as before
                // the flag existed: scores stay bit-identical.
                let classified = if keeps_every_score.contains(&true) {
                    m.classify_keeping_every_score(&image_views, &keeps_every_score)
                } else {
                    m.classify(&image_views)
                };
                classified.map(|cs| cs.into_iter().map(Output::Classification).collect())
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
        // The error's text and fault; `None` when the run was cancelled.
        let failure = match outcome {
            // A non-finite score means the forward pass went wrong (e.g. a GPU
            // fault); never hand such a result on — it would be stored and break
            // reads of the task. Failing the batch lets the scheduler retry it.
            Ok(Ok(results)) if results.iter().any(Output::has_non_finite) => {
                tracing::warn!(model = %self.spec.name, "model produced non-finite scores; batch failed");
                Some((
                    "model produced non-finite scores".to_string(),
                    Some(MachineFault::NonFinite),
                ))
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
            Ok(Ok(results)) => Some((
                format!(
                    "model returned {} results for {} inputs",
                    results.len(),
                    waiters.len()
                ),
                None,
            )),
            // Stopped between bands or windows: nothing went wrong.
            Ok(Err(InferenceError::Cancelled)) => None,
            Ok(Err(e)) => Some((e.to_string(), MachineFault::from_inference(&e))),
            Err(panic) => {
                // The model may be in a broken state after a panic: drop it
                // (and on Metal its device) so the next job reloads it fresh.
                self.recover_from_panic();
                let msg = panic.panic_message();
                tracing::error!(model = %self.spec.name, panic = %msg, "model panicked; unloaded");
                Some((format!("model panicked: {msg}"), Some(MachineFault::Panic)))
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
                .map_or(EngineError::Cancelled, |(message, fault)| {
                    EngineError::Inference { message, fault }
                });
            waiter.send(Err(error));
        }
    }
}

/// What a batch gave: an output per input, or the error.
type BatchResult = Result<Vec<Output>, InferenceError>;

/// On macOS, run the calling thread at user-interactive QoS, as candle's
/// rayon threads and Tokio's threads run; otherwise the scheduler may move a
/// model worker to the efficiency cores. Elsewhere this does nothing.
fn set_user_interactive_qos() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread's QoS class and takes no
    // pointers.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}
