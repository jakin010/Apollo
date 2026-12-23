use std::collections::BTreeMap;

use async_trait::async_trait;

use apollo_domain::value::Value;

use crate::Fence;
use crate::error::Result;

/// Model outputs by (content_hash, model, sr1), and URL hints to content.
///
/// `content_hash` is the BLAKE3 of the content (or of a derived value),
/// `model` the model's name and `sr1` its settings revision: an entry is a
/// hit only for the same three. Times are host unix seconds. A store is an
/// upsert that refreshes the output and `created_at`, and is fenced by the
/// claim on the task it was computed for, so a run whose task was deleted or
/// taken over caches nothing.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait CacheStore: Send + Sync {
    /// The output stored under the key, if it was stored at or after
    /// `fresh_after` (`0` for any age).
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<Value>>;

    /// The hits of [`CacheStore::cache_lookup`] for each of `content_hashes`,
    /// by content hash, in one read. A miss is absent; an empty list reads
    /// nothing. One output that can't be read fails the call.
    async fn cache_lookup_many(
        &self, content_hashes: &[String], model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<BTreeMap<String, Value>>;

    /// Stores `output` under the key while `task_id`'s claim is `fence`.
    /// Returns whether it wrote: `false` for a stale or cleared claim, or a
    /// task that isn't stored. [`Fence::Unchecked`] always writes.
    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, sr1: &str, output: &Value,
        fence: Fence<'_>,
    ) -> Result<bool>;

    /// The content hash a URL last resolved to under (model, sr1), if
    /// recorded at or after `fresh_after` (`0` for any age).
    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<String>>;

    /// Records the content hash a URL resolved to, fenced as
    /// [`CacheStore::cache_store`] is. Returns whether it wrote.
    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, sr1: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool>;

    /// Removes the `cache` and `url_cache` entries stored before `cutoff`
    /// (unix seconds). Returns how many it removed, from both tables.
    async fn purge_cache_before(&self, cutoff: i64) -> Result<u64>;
}
