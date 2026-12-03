use apollo_config::{ModelConfig, StrategyConfig, TriggerConfig};
use apollo_domain::Sample;
use apollo_media::Confirm;

use crate::ext::Flagging;

/// How a frame scan treats triggers: the model's trigger labels and threshold
/// (`[models.<l>.trigger]`), whether the strategy stops on one, and its
/// confirmation rule.
pub(super) struct ScanTrigger {
    pub(super) labels: Vec<u32>,
    pub(super) threshold: f32,
    /// Stop the scan on a (confirmed) trigger: the strategy's `early_exit`.
    pub(super) stop: bool,
    pub(super) rule: Option<Confirm>,
}

impl ScanTrigger {
    /// `None` when the model defines no trigger labels.
    pub(super) fn for_scan(strategy: &StrategyConfig, model: &ModelConfig) -> Option<Self> {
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
    pub(super) fn score(&self, frame: &Sample) -> f32 {
        frame.classification.trigger_score(&self.labels)
    }

    /// Whether the frame reaches the threshold on its own.
    pub(super) fn reached(&self, frame: &Sample) -> bool {
        frame.classification.triggered(&self.labels, self.threshold)
    }

    /// Whether the frame needs confirming: it reaches the threshold and was not
    /// itself sampled to confirm another frame.
    pub(super) fn candidate(&self, frame: &Sample) -> bool {
        self.reached(frame) && !Confirm::is_confirmation_frame(frame.index)
    }

    pub(super) fn flagging(&self) -> Flagging<'_> {
        Flagging {
            labels: &self.labels,
            threshold: self.threshold,
            rule: self.rule,
        }
    }
}
