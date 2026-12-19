use std::sync::Arc;
use std::time::Duration;

use apollo_config::ModelConfig;
use apollo_domain::cancel::CancelToken;
use apollo_domain::value::Value;
use apollo_domain::{Classification, Sample, Scan, TextOutput};
use tokio::sync::OnceCell;

use super::scan_view::{ScanAssembly, ScanView};
use super::video::Video;
use crate::error::EngineError;
use crate::runner::cache::ContentCache;
use crate::runner::part_run::blake3_hex;
use crate::runner::plan_run::MODEL_LOAD_TIMEOUT;
use crate::runner::run_services::RunServices;
use crate::workers::ModelHandle;

/// A text classifier over the text an earlier step read off a video part:
/// one classification per [`TimedText`](apollo_domain::TimedText) segment.
pub(in crate::runner) struct SegmentScan<'a> {
    label: &'a str,
    model: &'a ModelConfig,
    handle: &'a ModelHandle,
    video: &'a Video,
    cancel: &'a CancelToken,
    /// Where each segment's classification is looked up and kept, by the
    /// BLAKE3 of its text; none keeps nothing.
    cache: Option<&'a ContentCache<'a>>,
    /// Where the load publishes the repo labels it read; none publishes
    /// nothing.
    services: Option<&'a RunServices>,
    /// How the one load of the model's weights ended, set by the first
    /// segment the cache doesn't hold. A failure is kept too: the segments
    /// after it fail with it at once instead of loading again.
    loaded: OnceCell<Result<(), LoadFailure>>,
}

impl<'a> SegmentScan<'a> {
    pub(in crate::runner) fn new(
        label: &'a str, model: &'a ModelConfig, handle: &'a ModelHandle, video: &'a Video,
        cancel: &'a CancelToken,
    ) -> Self {
        Self {
            label,
            model,
            handle,
            video,
            cancel,
            cache: None,
            services: None,
            loaded: OnceCell::new(),
        }
    }

    /// The scan, taking each segment's classification from `cache` when it
    /// holds one for the segment's text, and keeping the ones it makes there.
    pub(in crate::runner) fn with_cache(mut self, cache: &'a ContentCache<'a>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// The scan, its model's load publishing the repo labels it read
    /// through `services` (see [`RunServices::loaded`]).
    pub(in crate::runner) fn with_services(mut self, services: &'a RunServices) -> Self {
        self.services = Some(services);
        self
    }

    /// Classifies `text`'s segments one by one, giving a scan of them: each
    /// label's highest score, and segments where the model's `trigger`
    /// labels reach its threshold. The video's frames without text count as
    /// clear samples for the segments (ending one, and bounding it), but are
    /// not listed. Segments go to the model a batch at a time, each
    /// classification bounded by the model's `timeout` from when its batch
    /// is sent, and the cancel token is checked before each batch. With a
    /// cache, a segment whose text it holds is not classified. The model
    /// loads before the first segment it classifies: text without segments,
    /// or with every segment cached, loads nothing.
    pub(in crate::runner) async fn run(&self, text: &TextOutput) -> Result<Scan, EngineError> {
        let label = self.label;
        let timeout = Duration::from_secs(u64::from(self.model.timeout));
        let batch = self.model.max_concurrent.max(1) as usize;
        let mut samples = Vec::with_capacity(text.parts.len() + text.blank.len());
        for (n, chunk) in text.parts.chunks(batch).enumerate() {
            if self.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let calls = chunk.iter().map(|part| async {
                let content_hash = self.cache.map(|_| blake3_hex(part.text.as_bytes()));
                if let (Some(cache), Some(hash)) = (self.cache, &content_hash)
                    && let Some(Value::Classification(cached)) =
                        cache.lookup(label, false, hash).await
                {
                    return Ok::<_, EngineError>(cached);
                }
                self.load().await?;
                let classification = tokio::time::timeout(
                    timeout,
                    self.handle
                        .classify_text(Arc::from(part.text.as_str()), self.cancel),
                )
                .await
                .map_err(|_| {
                    EngineError::Timeout(format!("model '{label}' timed out classifying text"))
                })??;
                if let (Some(cache), Some(hash)) = (self.cache, &content_hash) {
                    let value = Value::Classification(classification.clone());
                    cache.store_text(label, hash, &value).await;
                }
                Ok(classification)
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
        let parts = samples.len() as u32;
        for (i, &at) in text.blank.iter().enumerate() {
            samples.push(Sample::frame(
                parts + i as u32,
                at,
                Classification::default(),
            ));
        }
        let view = ScanView::segments(self.video.info.duration);
        let mut scan = Scan::assemble(samples, &view, self.model.trigger.as_ref());
        scan.samples.retain(|s| s.index < parts);
        Ok(scan)
    }

    /// Loads the model's weights once, waiting up to [`MODEL_LOAD_TIMEOUT`]
    /// before the model's own `timeout` starts. Every call after the first
    /// gets the first one's outcome.
    async fn load(&self) -> Result<(), EngineError> {
        self.loaded
            .get_or_init(|| async {
                let loaded = match tokio::time::timeout(
                    MODEL_LOAD_TIMEOUT,
                    self.handle.ensure_loaded(self.cancel),
                )
                .await
                {
                    Ok(Ok(_)) => {
                        if let Some(services) = self.services {
                            services.loaded(self.model, self.handle).await;
                        }
                        Ok(())
                    }
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(EngineError::load_timed_out(self.label, MODEL_LOAD_TIMEOUT)),
                };
                loaded.map_err(|error| LoadFailure::from(&error))
            })
            .await
            .clone()
            .map_err(LoadFailure::error)
    }
}

/// What a failed load gave, kept to fail each later segment with the same
/// error ([`EngineError`] isn't `Clone`).
#[derive(Clone)]
enum LoadFailure {
    Cancelled,
    WorkerGone,
    Unavailable(String),
}

impl From<&EngineError> for LoadFailure {
    fn from(error: &EngineError) -> Self {
        match error {
            EngineError::Cancelled => Self::Cancelled,
            EngineError::WorkerGone => Self::WorkerGone,
            EngineError::ModelUnavailable(message) => Self::Unavailable(message.clone()),
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl LoadFailure {
    fn error(self) -> EngineError {
        match self {
            Self::Cancelled => EngineError::Cancelled,
            Self::WorkerGone => EngineError::WorkerGone,
            Self::Unavailable(message) => EngineError::ModelUnavailable(message),
        }
    }
}
