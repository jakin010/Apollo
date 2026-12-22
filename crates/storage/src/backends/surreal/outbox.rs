use std::time::Duration;

use async_trait::async_trait;

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::PendingEventRow;
use crate::ClaimMode;
use crate::dto::PendingEvent;
use crate::error::Result;
use crate::ext::SurrealErrorExt;
use crate::store::OutboxStore;

/// The delivery-claim condition for `mode`, on an outbox record. A missing
/// `claim_until` is guarded explicitly: `NONE < time::now()` is true.
fn delivery_open(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "true",
        ClaimMode::Open => "claim = NONE",
        ClaimMode::Expired => {
            "(claim = NONE OR (claim_until != NONE AND claim_until < time::now()))"
        }
    }
}

#[async_trait]
impl OutboxStore for SurrealStorage {
    async fn pending_events(&self) -> Result<Vec<PendingEvent>> {
        let rows: Vec<PendingEventRow> = self
            .db
            .query(
                "SELECT task_id, state, created_at FROM outbox WHERE delivered = false
                 ORDER BY created_at, task_id",
            )
            .await?
            .take(0)?;
        rows.into_iter().map(PendingEvent::try_from).collect()
    }

    async fn count_pending_events(&self) -> Result<u64> {
        let count: Option<i64> = self
            .db
            .query(
                "SELECT VALUE count() FROM ONLY outbox WHERE delivered = false
                 GROUP ALL LIMIT 1",
            )
            .await?
            .take(0)?;
        Ok(u64::try_from(count.unwrap_or(0)).unwrap_or(0))
    }

    async fn claim_pending_events(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingEvent>> {
        let open = delivery_open(mode);
        let rows: Vec<PendingEventRow> = self
            .db
            .query(format!(
                "SELECT task_id, state FROM outbox
                 WHERE delivered = false
                   AND ($target = NONE OR target = NONE OR target = $target)
                   AND {open}
                 ORDER BY rand() LIMIT $limit"
            ))
            .bind(("target", target.map(str::to_string)))
            .bind(("limit", limit as i64))
            .await?
            .take(0)?;
        // In no particular order, so events that keep failing don't keep the
        // rest waiting. One statement per event: each runs (and may conflict
        // with another claimer) on its own, and a conflict only means not
        // claimed.
        let mut claimed = Vec::new();
        for chunk in rows.chunks(64) {
            let sql: String = (0..chunk.len())
                .map(|i| {
                    format!(
                        "UPDATE type::record('outbox', $t{i})
                         SET claim = $holder, claim_until = time::now() + $ttl
                         WHERE delivered = false AND {open} RETURN VALUE task_id;"
                    )
                })
                .collect();
            let mut q = self
                .db
                .query(sql)
                .bind(("holder", holder.to_string()))
                .bind(("ttl", ttl));
            for (i, row) in chunk.iter().enumerate() {
                q = q.bind((format!("t{i}"), row.task_id.clone()));
            }
            // A chunk that fails is not claimed; those claimed before it are
            // still returned.
            let mut resp = match q.await {
                Ok(resp) => resp,
                Err(e) if claimed.is_empty() => return Err(e.into()),
                Err(_) => break,
            };
            for (i, row) in chunk.iter().enumerate() {
                let won = resp.take::<Vec<String>>(i).unwrap_or_else(|e| {
                    if !e.is_conflict() {
                        tracing::warn!(task = %row.task_id, error = %e, "claiming a webhook delivery failed");
                    }
                    Vec::new()
                });
                if won.is_empty() {
                    continue;
                }
                // Not an error: the claims won so far must be returned.
                match row.state.parse() {
                    Ok(state) => claimed.push(PendingEvent {
                        task_id: row.task_id.clone(),
                        state,
                    }),
                    Err(e) => {
                        tracing::warn!(task = %row.task_id, error = %e, "a pending webhook has an invalid state; skipped");
                    }
                }
            }
        }
        Ok(claimed)
    }

    async fn renew_event_claims(
        &self, holder: &str, events: &[PendingEvent], ttl: Duration,
    ) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(events.len());
        for chunk in events.chunks(64) {
            let sql: String = (0..chunk.len())
                .map(|i| {
                    format!(
                        "UPDATE type::record('outbox', $t{i})
                         SET claim_until = time::now() + $ttl
                         WHERE delivered = false AND claim = $holder
                         RETURN VALUE task_id;"
                    )
                })
                .collect();
            let mut q = self
                .db
                .query(sql)
                .bind(("holder", holder.to_string()))
                .bind(("ttl", ttl));
            for (i, event) in chunk.iter().enumerate() {
                q = q.bind((format!("t{i}"), event.task_id.clone()));
            }
            let mut resp = q.await?;
            for i in 0..chunk.len() {
                // A statement that failed (a conflict) says nothing: the claim
                // is taken as held, and lapses by itself if it isn't.
                out.push(
                    resp.take::<Vec<String>>(i)
                        .map_or(true, |kept| !kept.is_empty()),
                );
            }
        }
        Ok(out)
    }

    async fn release_event_claim(&self, task_id: &str, holder: &str) -> Result<bool> {
        // Retried on a conflict (with this process's renewal of it, say).
        let released: Vec<String> = retry_conflicts(|| async {
            self.db
                .query(
                    "UPDATE type::record('outbox', $id)
                     SET claim = NONE, claim_until = NONE
                     WHERE delivered = false AND claim = $holder RETURN VALUE task_id",
                )
                .bind(("id", task_id.to_string()))
                .bind(("holder", holder.to_string()))
                .await?
                .take(0)
        })
        .await?;
        Ok(!released.is_empty())
    }

    async fn mark_event_delivered(&self, task_id: &str, holder: &str) -> Result<bool> {
        // Retried on a conflict (with this process's renewal of it, say): a
        // mark that fails leaves the event to be sent again.
        let marked: Vec<String> = retry_conflicts(|| async {
            self.db
                .query(
                    "UPDATE type::record('outbox', $id)
                     SET delivered = true, claim = NONE, claim_until = NONE
                     WHERE delivered = false AND claim = $holder RETURN VALUE task_id",
                )
                .bind(("id", task_id.to_string()))
                .bind(("holder", holder.to_string()))
                .await?
                .take(0)
        })
        .await?;
        Ok(!marked.is_empty())
    }
}
