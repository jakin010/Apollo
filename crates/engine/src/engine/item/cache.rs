//! The result cache's part in running an item: its keys, its fresh entries and
//! the URL fast path.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use apollo_domain::{Input, Item, Modality, ModelOutput, SystemTimeExt, Url};

use super::fetch::blake3_hex;
use crate::Engine;
use crate::ext::ItemExt;

impl Engine {
    /// Whether the result cache is configured and enabled.
    pub(super) fn cache_enabled(&self) -> bool {
        self.config().cache.as_ref().is_some_and(|c| c.enabled)
    }

    /// Lower bound (unix secs) on a cache entry's `created_at` for it to count as
    /// fresh: `now - ttl`, or `0` (no cutoff) when no TTL is configured.
    pub(super) fn cache_fresh_after(&self) -> i64 {
        match self.config().cache.as_ref().and_then(|c| c.ttl_secs) {
            Some(ttl) => crate::engine::cutoff_before(SystemTime::now().unix_secs(), ttl),
            None => 0,
        }
    }

    /// The key `label`'s results are cached under: its output fingerprint,
    /// from this run's config (the worker computing its results). `None` (no
    /// worker, its files couldn't be read, or a `pdq` list in the database):
    /// its results are neither looked up nor stored.
    pub(crate) fn cache_key(&self, label: &str) -> Option<Arc<str>> {
        self.live().registry.fingerprint(label)
    }

    /// [`Engine::cache_key`] for `label` run on `input` (`None`: on text read
    /// from it), kept apart per kind of media: the same bytes sent as an
    /// image and as a video give a classification and a scan.
    pub(crate) fn item_cache_key(&self, label: &str, input: Option<&Input>) -> Option<String> {
        let key = self.cache_key(label)?;
        Some(match input.map(Input::modality) {
            Some(Modality::Video) => format!("{key}:video"),
            Some(Modality::Audio) => format!("{key}:audio"),
            _ => key.to_string(),
        })
    }

    /// All-or-nothing URL fast path. If every not-yet-done model for this item
    /// resolves through the url->content-hash->result chain (fresh per the TTL),
    /// persist those results and return true. On a miss, nothing is persisted
    /// and it returns false so the caller fetches and hashes the actual bytes
    /// instead. A result that can't be stored also returns false, after the
    /// content hash and the results stored before it; the normal run then
    /// writes them again. Hits are counted only when all are stored, so the
    /// normal run's own cache hits don't count them twice.
    pub(super) async fn try_url_cache(
        &self, task_id: &str, idx: usize, item: &Item, url: &Url,
    ) -> bool {
        // A local file's path says nothing about its bytes.
        if apollo_media::LocalMedia::is_local_source(&url.main) {
            return false;
        }
        let fresh_after = self.cache_fresh_after();
        let url_hash = blake3_hex(url.main.as_bytes());
        let mut resolved: Vec<(String, ModelOutput)> = Vec::new();
        // The content the results came from, when they all came from the same.
        let mut content: Option<Option<String>> = None;
        for label in &item.models {
            if item.model_done(label) {
                continue;
            }
            let Some(rev) = self.item_cache_key(label, Some(&item.input)) else {
                return false;
            };
            let content_hash = match self
                .inner
                .storage
                .url_cache_lookup(&url_hash, label, &rev, fresh_after)
                .await
            {
                Ok(Some(ch)) => ch,
                _ => return false,
            };
            match self
                .inner
                .storage
                .cache_lookup(&content_hash, label, &rev, fresh_after)
                .await
            {
                // Not the kind of output the model gives now (see
                // `run_set_model`): run the item instead.
                Ok(Some(output)) if self.gives(label, &output) => {
                    resolved.push((label.clone(), output));
                }
                _ => return false,
            }
            content = match content {
                None => Some(Some(content_hash)),
                Some(Some(seen)) if seen == content_hash => Some(Some(seen)),
                Some(_) => Some(None),
            };
        }
        // Not stored: the item is fetched, rather than finished without its
        // content's hash.
        if let Some(Some(ch)) = content
            && !matches!(
                self.inner
                    .storage
                    .set_item_content_hash(task_id, idx, &ch, self.fence())
                    .await,
                Ok(true)
            )
        {
            return false;
        }
        let hits = resolved.len() as u64;
        for (label, output) in resolved {
            // A result that can't be stored: the item runs as if nothing
            // were cached (the results stored so far are written again).
            if self
                .store_result(task_id, idx, &label, &self.done_result(&label, output))
                .await
                .is_err()
            {
                return false;
            }
        }
        self.inner
            .metrics
            .cache_hits
            .fetch_add(hits, Ordering::Relaxed);
        true
    }

    /// Populate the content cache (and the url->content hint) after a successful
    /// model run. Best-effort.
    pub(super) async fn store_in_cache(
        &self, task_id: &str, label: &str, key: Option<&str>, content_hash: Option<&str>,
        url_hash: Option<&str>, output: &ModelOutput,
    ) {
        let (Some(ch), Some(rev)) = (content_hash, key) else {
            return;
        };
        match self
            .inner
            .storage
            .cache_store(task_id, ch, label, rev, output, self.fence())
            .await
        {
            Ok(true) => {}
            // The claim is gone: no hint either.
            Ok(false) => return,
            Err(e) => {
                tracing::warn!(task = %task_id, model = %label, error = %e, "cache store failed");
            }
        }
        if let Some(uh) = url_hash {
            self.store_url_hint(task_id, label, rev, uh, ch).await;
        }
    }

    /// Record the content a URL resolved to. Best-effort, fenced like the
    /// cached output.
    pub(super) async fn store_url_hint(
        &self, task_id: &str, label: &str, rev: &str, url: &str, ch: &str,
    ) {
        let _ = self
            .inner
            .storage
            .url_cache_store(task_id, url, label, rev, ch, self.fence())
            .await;
    }
}
