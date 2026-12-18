use std::time::Duration;

use sqlx::Row;

use super::SqliteStorage;
use super::clock::now_ms;
use crate::error::Result;
use crate::ext::StoredIntExt;
use crate::{ClaimMode, PendingWebhook};

/// The finished-webhook columns a finishing write sets. Binds: delivered,
/// target, holder, holder, ttl (ms).
pub(super) const DELIVERY_SET: &str = concat!(
    "webhook_delivered = ?, webhook_target = ?, webhook_claim = ?,
     webhook_claim_until = CASE WHEN ? IS NULL THEN NULL ELSE ",
    now_ms!(),
    " + ? END"
);

/// The delivery-claim condition for `mode`, on an item.
fn delivery_clause(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "1 = 1",
        ClaimMode::Open => "webhook_claim IS NULL",
        ClaimMode::Expired => concat!(
            "(webhook_claim IS NULL OR webhook_claim_until < ",
            now_ms!(),
            ")"
        ),
    }
}

impl SqliteStorage {
    pub(super) async fn sqlite_items_pending_webhook(&self) -> Result<Vec<PendingWebhook>> {
        let rows = sqlx::query(
            "SELECT task_id, idx FROM items
             WHERE webhook_delivered = 0 AND state IN ('completed', 'failed', 'cancelled')",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let task_id: String = r.try_get("task_id")?;
            let idx: i64 = r.try_get("idx")?;
            out.push(PendingWebhook {
                task_id,
                item_index: idx.stored()?,
            });
        }
        Ok(out)
    }

    pub(super) async fn sqlite_count_pending_webhooks(&self) -> Result<u64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM items
             WHERE webhook_delivered = 0 AND state IN ('completed', 'failed', 'cancelled')",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(count.cast_unsigned())
    }

    pub(super) async fn sqlite_claim_pending_webhooks(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingWebhook>> {
        let open = delivery_clause(mode);
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET webhook_claim = ?, webhook_claim_until = {} + ?
             WHERE rowid IN (SELECT rowid FROM items
                 WHERE webhook_delivered = 0 AND state IN ('completed', 'failed', 'cancelled')
                   AND (? IS NULL OR webhook_target IS NULL OR webhook_target = ?)
                   AND {open}
                 ORDER BY random() LIMIT ?)
             RETURNING task_id, idx",
            now_ms!()
        )))
        .bind(holder)
        .bind(ttl.as_millis() as i64)
        .bind(target)
        .bind(target)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let task_id: String = r.try_get("task_id")?;
            let idx: i64 = r.try_get("idx")?;
            out.push(PendingWebhook {
                task_id,
                item_index: idx.stored()?,
            });
        }
        Ok(out)
    }

    pub(super) async fn sqlite_renew_webhook_claims(
        &self, holder: &str, items: &[PendingWebhook], ttl: Duration,
    ) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(items.len());
        for p in items {
            let res = sqlx::query(concat!(
                "UPDATE items SET webhook_claim_until = ",
                now_ms!(),
                " + ? WHERE task_id = ? AND idx = ? AND webhook_delivered = 0 AND webhook_claim = ?"
            ))
            .bind(ttl.as_millis() as i64)
            .bind(&p.task_id)
            .bind(p.item_index as i64)
            .bind(holder)
            .execute(&self.pool)
            .await?;
            out.push(res.rows_affected() > 0);
        }
        Ok(out)
    }

    pub(super) async fn sqlite_release_webhook_claim(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE items SET webhook_claim = NULL, webhook_claim_until = NULL
             WHERE task_id = ? AND idx = ? AND webhook_delivered = 0 AND webhook_claim = ?",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(holder)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_mark_webhook_delivered(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE items SET webhook_delivered = 1, webhook_claim = NULL, webhook_claim_until = NULL
             WHERE task_id = ? AND idx = ? AND webhook_delivered = 0 AND webhook_claim = ?",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(holder)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
}
