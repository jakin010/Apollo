use std::collections::BTreeMap;

use apollo_domain::model::ModelLabels;
use apollo_domain::{Architecture, Confirm, Label, MediaKind, ModelInput};

/// What a check knows of one configured model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelFacts {
    pub architecture: Architecture,
    pub enabled: bool,
    pub labels: ModelLabels,
    /// The configured trigger.
    pub trigger: Option<ModelTrigger>,
    pub kept: KeptScores,
    /// How many labels a result keeps at most: 5 for vit and text models,
    /// siglip's `max_results`. `None` when nothing is cut by count.
    pub max_kept: Option<usize>,
    /// A pdq model that returns the hashes it computed.
    pub emits_hashes: bool,
    /// Whether the model has the video strategy that a video needs.
    pub video_strategy: bool,
    /// The confirmation rule of the model's video strategy.
    pub confirm: Option<Confirm>,
    /// What the model's video scan acts on.
    pub scan: Option<ModelTrigger>,
    /// Whether `scan` stops the video scan.
    pub early_exit: bool,
    /// Whether the labels or the threshold of `scan` come from `trigger`.
    pub scan_from_trigger: bool,
    /// False when the model comes from a repo without a set revision.
    pub pinned: bool,
    /// A reload holds the model back until the next restart.
    pub added_at_restart: bool,
}

/// Labels that fire at `threshold` or above.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelTrigger {
    pub labels: Vec<u32>,
    pub threshold: f32,
}

/// The lowest scores a result keeps, as the model's code applies them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeptScores {
    pub default: f32,
    /// A label's own lowest score, which replaces `default`, also when lower.
    pub by_label: BTreeMap<u32, f32>,
}

impl ModelFacts {
    /// Whether the model accepts an input of this kind.
    pub(crate) fn takes(&self, kind: MediaKind) -> bool {
        match kind {
            MediaKind::Image => self.architecture.input() == ModelInput::Image,
            MediaKind::Video => {
                self.architecture.input() == ModelInput::Image && self.video_strategy
            }
            MediaKind::Text => self.architecture.input() == ModelInput::Text,
            MediaKind::Audio => false,
        }
    }

    /// Every label named exactly `name`; none while the labels are pending.
    pub fn labels_named(&self, name: &str) -> Vec<&Label> {
        match &self.labels {
            ModelLabels::Known(labels) => {
                labels.iter().filter(|label| label.name == name).collect()
            }
            ModelLabels::LabelsPending => Vec::new(),
        }
    }

    /// The configured threshold, when the trigger covers label `id`.
    pub fn trigger_for(&self, id: u32) -> Option<f32> {
        self.trigger
            .as_ref()
            .filter(|trigger| trigger.labels.contains(&id))
            .map(|trigger| trigger.threshold)
    }

    /// The lowest score a result keeps for label `id`.
    pub fn lowest_kept(&self, id: u32) -> f32 {
        self.kept
            .by_label
            .get(&id)
            .copied()
            .unwrap_or(self.kept.default)
    }

    /// Whether the cut by count can leave out a label with this score. False
    /// while the labels are pending.
    pub fn can_hide(&self, score: f32) -> bool {
        let (Some(max_kept), ModelLabels::Known(labels)) = (self.max_kept, &self.labels) else {
            return false;
        };
        // `Classification::from_top` keeps these beside the top 5; siglip
        // doesn't use it.
        let always_kept = self.architecture != Architecture::Siglip && score > 0.90;
        labels.len() > max_kept && !always_kept
    }
}
