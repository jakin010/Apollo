use apollo_domain::MediaKind;
use apollo_domain::model::{Architecture, DeviceSpec, ModelLabels};

/// One configured model as `Catalog.Get` shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub name: String,
    pub architecture: Architecture,
    /// What the model reads: images (and a video's sampled frames), or text.
    pub modality: MediaKind,
    /// Its labels, or that they come from its repo and aren't read yet.
    pub labels: ModelLabels,
    /// Empty for a model without a Hub repo (a `path` or pdq model).
    pub repo: String,
    /// The repo's revision (`main` unless configured); empty without a repo.
    pub revision: String,
    /// The device its worker opened (`auto` resolved); `None` without a
    /// worker (a disabled model).
    pub device: Option<DeviceSpec>,
}
