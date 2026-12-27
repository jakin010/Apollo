use std::sync::Arc;
use std::time::Duration;

use apollo_config::{ModelConfig, StrategyConfig};
use apollo_domain::cancel::CancelToken;
use apollo_domain::value::Value;

use crate::blocklist::ListMatcher;
use crate::error::EngineError;
use crate::ext::ClassificationExt;
use crate::runner::run_services::RunServices;
use crate::runner::scan::{FrameScan, FrameScanEnd, ScanCheckpoint, Video};
use crate::runner::still_image::StillImage;
use crate::workers::{InputShape, ModelHandle};

/// A step whose model classifies: an image, the task's text, or text an
/// earlier step read. Each classification is bounded by the model's
/// `timeout`, which starts once its input is ready and its weights are
/// loaded.
pub(in crate::runner) struct ClassifyStep<'a> {
    label: &'a str,
    model: &'a ModelConfig,
    handle: &'a ModelHandle,
    shape: InputShape,
    cancel: &'a CancelToken,
    /// Images keep every label's score (a calibration run).
    keeps_every_score: bool,
    /// One version of the database list, the same for the whole step, that the
    /// model's hashes are matched against; without one, a hash left unmatched
    /// fails the step.
    list: Option<&'a dyn ListMatcher>,
    /// Where a video scan is counted; none counts nothing.
    services: Option<&'a RunServices>,
}

impl<'a> ClassifyStep<'a> {
    pub(in crate::runner) fn new(
        label: &'a str, model: &'a ModelConfig, handle: &'a ModelHandle, shape: InputShape,
        cancel: &'a CancelToken,
    ) -> Self {
        Self {
            label,
            model,
            handle,
            shape,
            cancel,
            keeps_every_score: false,
            list: None,
            services: None,
        }
    }

    /// The step, counting its video scans in `services`' model counters.
    pub(in crate::runner) fn with_services(mut self, services: &'a RunServices) -> Self {
        self.services = Some(services);
        self
    }

    /// The step, keeping every label's score of an image or a video's
    /// frames when `keeps_every_score`: no threshold, no `max_results`, no
    /// taxonomy child thresholds (see `RunProfile::keeps_every_score`).
    pub(in crate::runner) fn keeping_every_score(mut self, keeps_every_score: bool) -> Self {
        self.keeps_every_score = keeps_every_score;
        self
    }

    /// The step, matching the hashes its model leaves for a database list
    /// against `list`, taken for this step (see
    /// [`ListMatcher::match_hashes`]).
    pub(in crate::runner) fn matching(mut self, list: Option<&'a dyn ListMatcher>) -> Self {
        self.list = list;
        self
    }

    pub(in crate::runner) async fn image(&self, still: &StillImage) -> Result<Value, EngineError> {
        let image = still.input_for(self.shape).await?;
        let classification = self
            .bounded(
                self.handle
                    .classify_image_with(image, self.keeps_every_score, self.cancel),
                "classifying image",
            )
            .await?;
        let classification = match self.list {
            Some(list) => list
                .match_hashes(vec![classification])
                .await?
                .pop()
                .ok_or_else(|| {
                    EngineError::inference(format!(
                        "model '{}': matching its hash against the blocklist gave nothing",
                        self.label
                    ))
                })?,
            None => {
                classification.refuse_unmatched(self.label)?;
                classification
            }
        };
        Ok(Value::Classification(classification))
    }

    /// A scan of a video's frames, planned by `strategy`, stopping early
    /// only when `early_exit` lets it. With a checkpoint, the scan keeps its
    /// frames there and resumes from the ones stored.
    pub(in crate::runner) async fn video(
        &self, video: &Video, strategy: &StrategyConfig, checkpoint: Option<ScanCheckpoint<'_>>,
        early_exit: bool,
    ) -> Result<FrameScanEnd, EngineError> {
        let mut scan = FrameScan::new(
            self.label, self.model, strategy, self.handle, video, self.shape.size, self.cancel,
        );
        if !early_exit {
            scan = scan.without_early_exit();
        }
        if self.keeps_every_score {
            scan = scan.keeping_every_score();
        }
        if let Some(checkpoint) = checkpoint {
            scan = scan.with_checkpoint(checkpoint);
        }
        if let Some(list) = self.list {
            scan = scan.matching(list);
        }
        if let Some(services) = self.services {
            scan = scan.counting(services.model_metrics(self.label));
        }
        scan.run().await
    }

    /// The task's own text, all its windows.
    pub(in crate::runner) async fn text(&self, text: Arc<str>) -> Result<Value, EngineError> {
        let classification = self
            .bounded(
                self.handle.classify_text(text, self.cancel),
                "classifying text",
            )
            .await?;
        Ok(Value::Classification(classification))
    }

    async fn bounded<T>(
        &self, run: impl Future<Output = Result<T, EngineError>>, doing: &str,
    ) -> Result<T, EngineError> {
        let timeout = Duration::from_secs(u64::from(self.model.timeout));
        tokio::time::timeout(timeout, run).await.map_err(|_| {
            EngineError::Timeout(format!("model '{}' timed out {doing}", self.label))
        })?
    }
}
