use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use crossbeam_channel::Sender;
use tokio::sync::oneshot;

use apollo_domain::cancel::CancelToken;
use apollo_domain::{Classification, DecodedImage, Label};
use apollo_inference::DeviceNumerics;

use super::job::{Job, Payload};
use super::output::Output;
use super::worker::{Worker, WorkerStats};
use super::{InputShape, Loader, WorkerSpec};
use crate::dto::WorkerSnapshot;
use crate::error::{EngineError, MachineFault};
use crate::ext::CancelTokenExt;
use crate::metrics::ModelDevice;

/// Async-side handle to a model worker.
pub(crate) struct ModelHandle {
    tx: Sender<Job>,
    stats: Arc<WorkerStats>,
    numerics: DeviceNumerics,
}

impl ModelHandle {
    /// Open the spec's device by the device table's row for its
    /// architecture, then spawn the worker thread on it and return its
    /// handle. A device that can't be opened or that the table refuses is a
    /// config error naming the model, the device and where it came from.
    pub(crate) fn spawn(spec: WorkerSpec, loader: Loader) -> Result<Self, EngineError> {
        let device = spec.device.open(&spec.name, spec.architecture)?;
        let numerics = DeviceNumerics::from(&device);
        let (tx, rx) = crossbeam_channel::unbounded::<Job>();
        let stats = Arc::new(WorkerStats::default());
        stats.device.set(spec.device.spec, &device);
        stats
            .preload_attempted
            .store(!spec.preloads(), Ordering::SeqCst);
        let worker_stats = Arc::clone(&stats);
        let name = spec.name.clone();
        std::thread::Builder::new()
            .name(format!("apollo-model-{name}"))
            .spawn(move || Worker::new(spec, device, loader, worker_stats).run(&rx))
            .map_err(|e| {
                EngineError::model_fault(
                    format!("starting the worker of model '{name}': {e}"),
                    MachineFault::Load,
                )
            })?;
        Ok(Self {
            tx,
            stats,
            numerics,
        })
    }

    /// What computes the model's numbers on the device the worker opened.
    pub(crate) fn numerics(&self) -> &DeviceNumerics {
        &self.numerics
    }

    /// The device the worker has open.
    pub(crate) fn device(&self) -> &ModelDevice {
        &self.stats.device
    }

    pub(crate) fn snapshot(&self) -> WorkerSnapshot {
        let s = &self.stats;
        let ms = s.last_used_ms.load(Ordering::Relaxed);
        let size = s.input_size.load(Ordering::Relaxed);
        WorkerSnapshot {
            loaded: s.loaded.load(Ordering::Relaxed),
            input_size: (size > 0).then_some(size),
            loads: s.loads.load(Ordering::Relaxed),
            classified: s.classified.load(Ordering::Relaxed),
            last_used: (ms > 0).then(|| UNIX_EPOCH + Duration::from_millis(ms)),
            queued_jobs: self.tx.len(),
        }
    }

    /// Whether a pinned model has tried its first load (always true for
    /// one that isn't pinned).
    pub(crate) fn preload_attempted(&self) -> bool {
        self.stats.preload_attempted.load(Ordering::SeqCst)
    }

    /// The labels the model's weights were last loaded with, once they have
    /// been, when they are the model's labels (`LoadedModel::known_labels`).
    pub(crate) fn labels(&self) -> Option<Vec<Label>> {
        let labels = self.stats.labels.lock();
        labels.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Wait until the model's weights are loaded and return its input shape.
    /// Cheap when already resident. A cancel ends the wait; a load already
    /// begun goes on in the worker.
    pub(crate) async fn ensure_loaded(
        &self, cancel: &CancelToken,
    ) -> Result<InputShape, EngineError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::Load {
                cancel: cancel.clone(),
                reply,
            })
            .map_err(|_| EngineError::WorkerGone)?;
        cancel
            .unless_fired(rx)
            .await?
            .map_err(|_| EngineError::WorkerGone)?
    }

    #[cfg(test)]
    pub(crate) async fn classify_image(
        &self, image: Arc<DecodedImage>, cancel: &CancelToken,
    ) -> Result<Classification, EngineError> {
        self.classify_image_with(image, false, cancel).await
    }

    /// [`classify_image`](Self::classify_image), keeping every label's score
    /// when `keeps_every_score`: no threshold, no `max_results`, no taxonomy
    /// child thresholds (siglip; other models select as usual).
    pub(crate) async fn classify_image_with(
        &self, image: Arc<DecodedImage>, keeps_every_score: bool, cancel: &CancelToken,
    ) -> Result<Classification, EngineError> {
        self.run(Payload::Image(image), keeps_every_score, cancel)
            .await?
            .into_classification()
    }

    pub(crate) async fn classify_text(
        &self, text: Arc<str>, cancel: &CancelToken,
    ) -> Result<Classification, EngineError> {
        self.run(Payload::Text(text), false, cancel)
            .await?
            .into_classification()
    }

    /// The text in an image, from a model that reads text.
    pub(crate) async fn read_image(
        &self, image: Arc<DecodedImage>, cancel: &CancelToken,
    ) -> Result<String, EngineError> {
        match self.run(Payload::Image(image), false, cancel).await? {
            Output::Text(text) => Ok(text),
            Output::Classification(_) => Err(EngineError::Incompatible(
                "the model classifies images; it does not read text".into(),
            )),
        }
    }

    async fn run(
        &self, input: Payload, keeps_every_score: bool, cancel: &CancelToken,
    ) -> Result<Output, EngineError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::Run {
                input,
                keeps_every_score,
                cancel: cancel.clone(),
                reply,
            })
            .map_err(|_| EngineError::WorkerGone)?;
        rx.await.map_err(|_| EngineError::WorkerGone)?
    }
}
