use std::time::SystemTime;

use apollo_domain::{ModelOutput, SystemTimeExt};

use super::SurrealStorage;
use super::item::held;
use crate::Fence;
use crate::error::Result;

/// Cache a model output while the fence holds; returns whether it did. Like
/// [`APPEND_SAMPLES`](super::sample::APPEND_SAMPLES), it writes the task row too, so it can't land after a
/// delete of the task, which removed the content's entries.
const CACHE_STORE: &str = concat!(
    "IF ",
    held!(),
    " {
        UPSERT type::record('cache', [$ch, $model, $rev]) SET
            content_hash = $ch, model = $model, revision = $rev,
            output_json = $output, created_at = $ts;
        UPDATE type::record('task', $tid) SET touch = rand::uuid();
        true
    } ELSE { false }"
);

/// Record a URL's content hash while the fence holds (see [`CACHE_STORE`]).
const URL_CACHE_STORE: &str = concat!(
    "IF ",
    held!(),
    " {
        UPSERT type::record('url_cache', [$uh, $model, $rev]) SET
            url_hash = $uh, model = $model, revision = $rev,
            content_hash = $ch, created_at = $ts;
        UPDATE type::record('task', $tid) SET touch = rand::uuid();
        true
    } ELSE { false }"
);

impl SurrealStorage {
    pub(super) async fn surreal_cache_lookup(
        &self, content_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<ModelOutput>> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE output_json FROM type::record('cache', [$ch, $model, $rev])
                 WHERE created_at >= $fresh",
            )
            .bind(("ch", content_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("fresh", fresh_after))
            .await?;
        let rows: Vec<String> = resp.take(0)?;
        match rows.into_iter().next() {
            Some(j) => Ok(Some(serde_json::from_str(&j)?)),
            None => Ok(None),
        }
    }

    pub(super) async fn surreal_cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, revision: &str,
        output: &ModelOutput, fence: Fence<'_>,
    ) -> Result<bool> {
        let json = serde_json::to_string(output)?;
        let mut resp = self
            .db
            .query(CACHE_STORE)
            .bind(("tid", task_id.to_string()))
            .bind(("ch", content_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("output", json))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_url_cache_lookup(
        &self, url_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<String>> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE content_hash FROM type::record('url_cache', [$uh, $model, $rev])
                 WHERE created_at >= $fresh",
            )
            .bind(("uh", url_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("fresh", fresh_after))
            .await?;
        let rows: Vec<String> = resp.take(0)?;
        Ok(rows.into_iter().next())
    }

    pub(super) async fn surreal_url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, revision: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let mut resp = self
            .db
            .query(URL_CACHE_STORE)
            .bind(("tid", task_id.to_string()))
            .bind(("uh", url_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("ch", content_hash.to_string()))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        // Count first, then delete the same predicate (mirrors
        // purge_finished_before); an entry written in between is simply fresh.
        let mut resp = self
            .db
            .query(
                "SELECT VALUE created_at FROM cache WHERE created_at < $cutoff;
                 SELECT VALUE created_at FROM url_cache WHERE created_at < $cutoff;",
            )
            .bind(("cutoff", cutoff_unix_secs))
            .await?;
        let content: Vec<i64> = resp.take(0)?;
        let urls: Vec<i64> = resp.take(1)?;
        if content.is_empty() && urls.is_empty() {
            return Ok(0);
        }
        self.db
            .query(
                "DELETE cache WHERE created_at < $cutoff;
                 DELETE url_cache WHERE created_at < $cutoff;",
            )
            .bind(("cutoff", cutoff_unix_secs))
            .await?
            .check()?;
        Ok((content.len() + urls.len()) as u64)
    }
}
