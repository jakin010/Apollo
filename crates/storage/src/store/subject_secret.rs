use apollo_domain::privacy::SecretId;
use async_trait::async_trait;

use crate::error::Result;

/// Which subject secret the instances on this database accept: its id, never
/// the secret.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait SubjectSecretStore: Send + Sync {
    /// The stored id, if any.
    async fn secret_id(&self) -> Result<Option<SecretId>>;

    /// Stores `id` (from `node`) unless one is stored already; never
    /// overwrites. Returns the id stored afterwards, this call's or the
    /// earlier one: callers racing on an empty database all get the same one.
    async fn publish_secret_id(&self, id: &SecretId, node: &str) -> Result<SecretId>;

    /// Stores `id` (from `node`), replacing any stored one.
    async fn replace_secret_id(&self, id: &SecretId, node: &str) -> Result<()>;
}
