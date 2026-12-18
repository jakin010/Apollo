use async_trait::async_trait;

use apollo_domain::Revocation;

use crate::{SharedKey, StorageError};

/// Shared auth: the public key and token revocations.
///
/// On a database instances share, the public key they all verify tokens with
/// (its private key stays on the host that made it), and the token
/// revocations they all apply.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait AuthStore: Send + Sync {
    /// The stored public key, if any.
    async fn auth_key(&self) -> Result<Option<SharedKey>, StorageError>;

    /// Store `public_key` (from `node`) unless a key is stored already; never
    /// overwrites. Returns the key stored afterwards, this call's or the
    /// earlier one: callers racing on an empty database all get the same one.
    async fn publish_auth_key(
        &self, public_key: &str, node: &str,
    ) -> Result<SharedKey, StorageError>;

    /// Store `public_key` (from `node`), replacing any stored key: a rotation.
    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<(), StorageError>;

    /// Record a revocation (again: refreshes when it was revoked).
    async fn add_revocation(&self, revocation: &Revocation) -> Result<(), StorageError>;

    /// Remove a revocation. Returns whether it was stored.
    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool, StorageError>;

    /// Every stored revocation (rows of a kind this version doesn't know are
    /// left out).
    async fn revocations(&self) -> Result<Vec<Revocation>, StorageError>;
}
