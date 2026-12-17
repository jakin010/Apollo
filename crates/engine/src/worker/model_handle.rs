use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, UNIX_EPOCH};

use crossbeam_channel::Sender;
use tokio::sync::oneshot;

use apollo_domain::{Classification, DecodedImage, Label};

use super::job::{Job, Payload};
use super::output::Output;
use super::worker::{Worker, WorkerStats};
use super::{InputShape, Loader, WorkerSpec};
use crate::dto::WorkerSnapshot;
use crate::error::EngineError;

/// Async-side handle to a model worker.
pub(crate) struct ModelHandle {
    tx: Sender<Job>,
    stats: Arc<WorkerStats>,
}

impl ModelHandle {
    /// Spawn the worker thread and return its handle.
    pub(crate) fn spawn(spec: WorkerSpec, loader: Loader) -> Result<Self, EngineError> {
        let (tx, rx) = crossbeam_channel::unbounded::<Job>();
        let stats = Arc::new(WorkerStats::default());
        stats
            .preload_attempted
            .store(!spec.keep_in_memory, Ordering::SeqCst);
        let worker_stats = Arc::clone(&stats);
        let name = spec.name.clone();
        std::thread::Builder::new()
            .name(format!("apollo-model-{name}"))
            .spawn(move || Worker::new(spec, loader, worker_stats).run(&rx))
            .map_err(|e| {
                EngineError::ModelUnavailable(format!("starting the worker of model '{name}': {e}"))
            })?;
        Ok(Self { tx, stats })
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

    /// The labels the model's weights were loaded with, once they have been.
    pub(crate) fn labels(&self) -> Option<&[Label]> {
        self.stats.labels.get().map(Vec::as_slice)
    }

    /// Wait until the model's weights are loaded and return its input shape.
    /// Cheap when already resident.
    pub(crate) async fn ensure_loaded(&self) -> Result<InputShape, EngineError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::Load { reply })
            .map_err(|_| EngineError::WorkerGone)?;
        rx.await.map_err(|_| EngineError::WorkerGone)?
    }

    pub(crate) async fn classify_image(
        &self, image: Arc<DecodedImage>,
    ) -> Result<Classification, EngineError> {
        self.run(Payload::Image(image)).await?.into_classification()
    }

    pub(crate) async fn classify_text(
        &self, text: Arc<str>,
    ) -> Result<Classification, EngineError> {
        self.run(Payload::Text(text)).await?.into_classification()
    }

    /// The text in an image, from a model that reads text.
    pub(crate) async fn read_image(&self, image: Arc<DecodedImage>) -> Result<String, EngineError> {
        match self.run(Payload::Image(image)).await? {
            Output::Text(text) => Ok(text),
            Output::Classification(_) => Err(EngineError::Incompatible(
                "the model classifies images; it does not read text".into(),
            )),
        }
    }

    async fn run(&self, input: Payload) -> Result<Output, EngineError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::Run { input, reply })
            .map_err(|_| EngineError::WorkerGone)?;
        rx.await.map_err(|_| EngineError::WorkerGone)?
    }
}
