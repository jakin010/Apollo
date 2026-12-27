use apollo_domain::Classification;
use async_trait::async_trait;

use crate::error::EngineError;

/// A database list as one scan or step matches against it: one version of
/// the list, however long the scan takes.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub(crate) trait ListMatcher: Send + Sync {
    /// Match `classifications` from a run of the model against the list. Each
    /// names the version it was matched with.
    async fn match_hashes(
        &self, classifications: Vec<Classification>,
    ) -> Result<Vec<Classification>, EngineError>;
}
