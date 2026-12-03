use apollo_domain::{Architecture, Label, MediaKind, OutputKind};

use super::Trigger;

/// One configured model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub name: String,
    pub architecture: Architecture,
    pub repo: String,
    /// Input kinds it accepts: images (and video, with a video strategy), or
    /// text.
    pub accepts: Vec<MediaKind>,
    /// What it gives: scores for its labels, or the text it read.
    pub output: OutputKind,
    pub enabled: bool,
    /// Weights currently in memory.
    pub loaded: bool,
    /// Empty when they cannot be read without downloading the model.
    pub labels: Vec<Label>,
    /// What counts as a trigger (`[models.<l>.trigger]`).
    pub trigger: Option<Trigger>,
    pub video_strategy: Option<String>,
    /// Its config revision (see
    /// [`config_revision`](apollo_inference::ModelConfigExt::config_revision)):
    /// what its new results record. `None` when it is disabled, or its files
    /// can't be read.
    pub config_revision: Option<String>,
}
