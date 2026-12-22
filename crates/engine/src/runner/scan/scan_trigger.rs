use apollo_config::{ModelConfig, StrategyConfig, TriggerConfig};
use apollo_domain::Sample;
use apollo_domain::value::Confirm;
use apollo_media::ConfirmExt;

/// What drives a frame scan: the labels and threshold of `[models.x.scan]`
/// (each falling back to the model's `trigger`), whether the strategy stops
/// on them, and its confirmation rule. Early exit, confirmation and refine
/// act on these; the trigger itself sets only `triggered` and segments.
pub(super) struct ScanTrigger {
    pub(super) labels: Vec<u32>,
    pub(super) threshold: f32,
    /// Stop the scan on a (confirmed) hit: the strategy's `early_exit`.
    pub(super) stop: bool,
    pub(super) rule: Option<Confirm>,
}

impl ScanTrigger {
    /// `None` when neither `[models.x.scan]` nor the trigger names labels.
    pub(super) fn for_scan(strategy: &StrategyConfig, model: &ModelConfig) -> Option<Self> {
        let TriggerConfig { labels, threshold } = model.effective_scan()?;
        (!labels.is_empty()).then(|| Self {
            labels,
            threshold,
            stop: strategy.early_exit,
            rule: strategy.confirm(),
        })
    }

    /// The frame's highest score on the scan labels.
    pub(super) fn score(&self, frame: &Sample) -> f32 {
        frame.classification.trigger_score(&self.labels)
    }

    /// Whether the frame reaches the threshold on its own.
    pub(super) fn reached(&self, frame: &Sample) -> bool {
        frame.classification.triggered(&self.labels, self.threshold)
    }

    /// Whether the frame needs confirming: it reaches the threshold and was
    /// not itself sampled to confirm another frame.
    pub(super) fn candidate(&self, frame: &Sample) -> bool {
        self.reached(frame) && !Confirm::is_confirmation_frame(frame.index)
    }
}
