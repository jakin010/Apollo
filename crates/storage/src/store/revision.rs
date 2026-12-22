use async_trait::async_trait;

use crate::error::Result;

/// Compiled plans by hash, written create-if-absent.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait RevisionStore: Send + Sync {
    /// Stores `plan` under `hash` unless a plan is already stored under it.
    /// A stored plan is never overwritten, and finding one counts as success:
    /// the same hash is the same plan.
    async fn put_revision(&self, hash: &str, plan: &[u8]) -> Result<()>;

    /// The plan stored under `hash`, or `None` for an unknown hash.
    async fn revision(&self, hash: &str) -> Result<Option<Vec<u8>>>;
}
