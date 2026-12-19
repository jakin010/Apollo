use apollo_domain::MediaKind;
use apollo_domain::model::{Architecture, DeviceSpec, ModelLabels};

/// One configured model as `Catalog.Get` shows it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CatalogEntry {
    pub(crate) name: String,
    pub(crate) architecture: Architecture,
    /// What the model reads: images (and a video's sampled frames), or text.
    pub(crate) modality: MediaKind,
    /// Its labels, or that they come from its repo and aren't read yet.
    pub(crate) labels: ModelLabels,
    /// Empty for a model without a Hub repo (a `path` or pdq model).
    pub(crate) repo: String,
    /// The repo's revision (`main` unless configured); empty without a repo.
    pub(crate) revision: String,
    /// The device its worker opened (`auto` resolved); `None` without a
    /// worker (a disabled model).
    pub(crate) device: Option<DeviceSpec>,
}
