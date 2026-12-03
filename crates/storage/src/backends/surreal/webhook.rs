use std::time::Duration;

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::PendingRow;
use crate::error::Result;
use crate::ext::{StoredIntExt, SurrealErrorExt};
use crate::{ClaimMode, PendingWebhook};

/// The delivery-claim condition for `mode`, on an item. A missing
/// `webhook_claim_until` is guarded explicitly: `NONE < time::now()` is true.
fn delivery_open(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "true",
        ClaimMode::Open => "webhook_claim = NONE",
        ClaimMode::Expired => {
            "(webhook_claim = NONE
              OR (webhook_claim_until != NONE AND webhook_claim_until < time::now()))"
        }
    }
}

impl SurrealStorage {
    pub(super) async fn surreal_items_pending_webhook(&self) -> Result<Vec<PendingWebhook>> {
        let mut resp = self
            .db
            .query(
                "SELECT task_id, idx FROM item
                 WHERE webhook_delivered = false
                   AND state IN ['completed', 'failed', 'cancelled']",
            )
            .await?;
        let rows: Vec<PendingRow> = resp.take(0)?;
        rows.into_iter()
            .map(|r| {
                Ok(PendingWebhook {
                    task_id: r.task_id,
                    item_index: r.idx.stored()?,
                })
            })
            .collect()
    }

    pub(super) async fn surreal_count_pending_webhooks(&self) -> Result<u64> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE count() FROM ONLY item
                 WHERE webhook_delivered = false
                   AND state IN ['completed', 'failed', 'cancelled']
                 GROUP ALL LIMIT 1",
            )
            .await?;
        let count: Option<i64> = resp.take(0)?;
        Ok(u64::try_from(count.unwrap_or(0)).unwrap_or(0))
    }

    pub(super) async fn surreal_claim_pending_webhooks(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingWebhook>> {
        let open = delivery_open(mode);
        let mut resp = self
            .db
            .query(format!(
                "SELECT task_id, idx FROM item
                 WHERE webhook_delivered = false
                   AND state IN ['completed', 'failed', 'cancelled']
                   AND ($target = NONE OR webhook_target = NONE OR webhook_target = $target)
                   AND {open}
                 ORDER BY rand() LIMIT $limit"
            ))
            .bind(("target", target.map(str::to_string)))
            .bind(("limit", limit as i64))
            .await?;
        let rows: Vec<PendingRow> = resp.take(0)?;
        // In no particular order, so events that keep failing don't keep the
        // rest waiting. One statement per item: each runs (and may conflict
        // with another claimer) on its own, and a conflict only means not
        // claimed.
        let mut claimed = Vec::new();
        for chunk in rows.chunks(64) {
            let sql: String = (0..chunk.len())
                .map(|i| {
                    format!(
                        "UPDATE type::record('item', [$t{i}, $x{i}])
                         SET webhook_claim = $holder, webhook_claim_until = time::now() + $ttl
                         WHERE webhook_delivered = false AND {open} RETURN VALUE idx;"
                    )
                })
                .collect();
            let mut q = self
                .db
                .query(sql)
                .bind(("holder", holder.to_string()))
                .bind(("ttl", ttl));
            for (i, r) in chunk.iter().enumerate() {
                q = q
                    .bind((format!("t{i}"), r.task_id.clone()))
                    .bind((format!("x{i}"), r.idx));
            }
            // A chunk that fails is not claimed; those claimed before it are
            // still returned.
            let mut resp = match q.await {
                Ok(resp) => resp,
                Err(e) if claimed.is_empty() => return Err(e.into()),
                Err(_) => break,
            };
            for (i, r) in chunk.iter().enumerate() {
                let won = resp.take::<Vec<i64>>(i).unwrap_or_else(|e| {
                    if !e.is_conflict() {
                        tracing::warn!(task = %r.task_id, error = %e, "claiming a webhook delivery failed");
                    }
                    Vec::new()
                });
                if !won.is_empty() {
                    // Not an error: the claims won so far must be returned.
                    let Ok(item_index) = r.idx.stored() else {
                        tracing::warn!(task = %r.task_id, item = r.idx, "a pending webhook has an invalid item number; skipped");
                        continue;
                    };
                    claimed.push(PendingWebhook {
                        task_id: r.task_id.clone(),
                        item_index,
                    });
                }
            }
        }
        Ok(claimed)
    }

    pub(super) async fn surreal_renew_webhook_claims(
        &self, holder: &str, items: &[PendingWebhook], ttl: Duration,
    ) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(items.len());
        for chunk in items.chunks(64) {
            let sql: String = (0..chunk.len())
                .map(|i| {
                    format!(
                        "UPDATE type::record('item', [$t{i}, $x{i}])
                         SET webhook_claim_until = time::now() + $ttl
                         WHERE webhook_delivered = false AND webhook_claim = $holder
                         RETURN VALUE idx;"
                    )
                })
                .collect();
            let mut q = self
                .db
                .query(sql)
                .bind(("holder", holder.to_string()))
                .bind(("ttl", ttl));
            for (i, p) in chunk.iter().enumerate() {
                q = q
                    .bind((format!("t{i}"), p.task_id.clone()))
                    .bind((format!("x{i}"), p.item_index as i64));
            }
            let mut resp = q.await?;
            for i in 0..chunk.len() {
                // A statement that failed (a conflict) says nothing: the claim
                // is taken as held, and lapses by itself if it isn't.
                out.push(
                    resp.take::<Vec<i64>>(i)
                        .map_or(true, |kept| !kept.is_empty()),
                );
            }
        }
        Ok(out)
    }

    pub(super) async fn surreal_release_webhook_claim(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        // Retried on a conflict (with this process's renewal of it, say).
        let released: Vec<i64> = retry_conflicts(|| async {
            self.db
                .query(
                    "UPDATE type::record('item', [$tid, $idx])
                     SET webhook_claim = NONE, webhook_claim_until = NONE
                     WHERE webhook_delivered = false AND webhook_claim = $holder RETURN VALUE idx",
                )
                .bind(("tid", task_id.to_string()))
                .bind(("idx", item as i64))
                .bind(("holder", holder.to_string()))
                .await?
                .take(0)
        })
        .await?;
        Ok(!released.is_empty())
    }

    pub(super) async fn surreal_mark_webhook_delivered(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        // Retried on a conflict (with this process's renewal of it, say): a
        // mark that fails leaves the event to be sent again.
        let marked: Vec<i64> = retry_conflicts(|| async {
            self.db
                .query(
                    "UPDATE type::record('item', [$tid, $idx])
                     SET webhook_delivered = true, webhook_claim = NONE, webhook_claim_until = NONE
                     WHERE webhook_delivered = false AND webhook_claim = $holder RETURN VALUE idx",
                )
                .bind(("tid", task_id.to_string()))
                .bind(("idx", item as i64))
                .bind(("holder", holder.to_string()))
                .await?
                .take(0)
        })
        .await?;
        Ok(!marked.is_empty())
    }
}
