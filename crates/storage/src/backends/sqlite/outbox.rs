use std::time::Duration;

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::SqliteStorage;
use super::clock::now_ms;
use crate::ClaimMode;
use crate::dto::PendingEvent;
use crate::error::Result;
use crate::store::OutboxStore;

/// The delivery-claim condition for `mode`, on an outbox row.
fn delivery_clause(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "1 = 1",
        ClaimMode::Open => "claim IS NULL",
        ClaimMode::Expired => concat!(
            "(claim IS NULL OR claim_until IS NULL OR claim_until < ",
            now_ms!(),
            ")"
        ),
    }
}

#[async_trait]
impl OutboxStore for SqliteStorage {
    async fn pending_events(&self) -> Result<Vec<PendingEvent>> {
        sqlx::query(
            "SELECT task_id, state FROM outbox WHERE delivered = 0
             ORDER BY created_at, task_id",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(event_from)
        .collect()
    }

    async fn count_pending_events(&self) -> Result<u64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox WHERE delivered = 0")
            .fetch_one(&self.pool)
            .await?;
        Ok(count.cast_unsigned())
    }

    async fn claim_pending_events(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingEvent>> {
        let open = delivery_clause(mode);
        // In no particular order, so events that keep failing don't keep the
        // rest waiting.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE outbox SET claim = ?, claim_until = {} + ?
             WHERE task_id IN (SELECT task_id FROM outbox
                 WHERE delivered = 0
                   AND (? IS NULL OR target IS NULL OR target = ?)
                   AND {open}
                 ORDER BY random() LIMIT ?)
             RETURNING task_id, state",
            now_ms!()
        )))
        .bind(holder)
        .bind(ttl.as_millis() as i64)
        .bind(target)
        .bind(target)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(event_from).collect()
    }

    async fn renew_event_claims(
        &self, holder: &str, events: &[PendingEvent], ttl: Duration,
    ) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(events.len());
        for event in events {
            let res = sqlx::query(concat!(
                "UPDATE outbox SET claim_until = ",
                now_ms!(),
                " + ? WHERE task_id = ? AND delivered = 0 AND claim = ?"
            ))
            .bind(ttl.as_millis() as i64)
            .bind(&event.task_id)
            .bind(holder)
            .execute(&self.pool)
            .await?;
            out.push(res.rows_affected() > 0);
        }
        Ok(out)
    }

    async fn release_event_claim(&self, task_id: &str, holder: &str) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE outbox SET claim = NULL, claim_until = NULL
             WHERE task_id = ? AND delivered = 0 AND claim = ?",
        )
        .bind(task_id)
        .bind(holder)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn mark_event_delivered(&self, task_id: &str, holder: &str) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE outbox SET delivered = 1, claim = NULL, claim_until = NULL
             WHERE task_id = ? AND delivered = 0 AND claim = ?",
        )
        .bind(task_id)
        .bind(holder)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
}

/// An event from its `task_id` and `state` columns.
fn event_from(row: &SqliteRow) -> Result<PendingEvent> {
    Ok(PendingEvent {
        task_id: row.try_get("task_id")?,
        state: row.try_get::<String, _>("state")?.parse()?,
    })
}
