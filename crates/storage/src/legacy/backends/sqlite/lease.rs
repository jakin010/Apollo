use std::fmt::Write as _;
use std::time::Duration;

use sqlx::Row;

use super::SqliteStorage;
use super::bind::Bind;
use super::clock::now_ms;
use crate::error::Result;
use crate::{ClaimMode, Claimable, Held, Lease, Renewal, TaskCursor};

/// Which tasks a claim may take: unfinished ones, and cancelled ones with
/// unfinished items. Prefix it with the task table's alias-free columns.
const CLAIMABLE_STATE: &str = "(state IN ('queued', 'processing')
     OR (state = 'cancelled' AND EXISTS (SELECT 1 FROM items
         WHERE items.task_id = tasks.id AND items.state IN ('queued', 'processing', 'retrying'))))";

/// The lease condition for `mode`.
fn lease_clause(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "1 = 1",
        ClaimMode::Open => "claim IS NULL",
        ClaimMode::Expired => concat!(
            "(claim IS NULL OR (lease_until IS NOT NULL AND lease_until < ",
            now_ms!(),
            "))"
        ),
    }
}

/// Pinned to another node, and that node's lease ended less than the grace
/// ago: not claimable, unless it's cancelled (finishing it reads no input).
/// Binds: this node, the grace in ms.
const PIN_CLAUSE: &str = concat!(
    "(state = 'cancelled' OR pin IS NULL OR pin = ? OR (lease_until IS NOT NULL AND lease_until < ",
    now_ms!(),
    " - ?))"
);

/// What [`Claimable`] reports beyond the row. Binds: this node (twice), the
/// grace in ms.
const CLAIMABLE_FIELDS: &str = concat!(
    "id, state, created_at,
     CASE WHEN state != 'cancelled' AND pin IS NOT NULL AND pin != ? THEN pin END AS abandoned_pin,
     COALESCE(pin = ?, 0) AS pinned_here,
     ((claim IS NULL AND lease_until IS NULL)
        OR (lease_until IS NOT NULL AND lease_until < ",
    now_ms!(),
    " - ?)) AS stale"
);

impl SqliteStorage {
    pub(super) async fn sqlite_claimable_tasks(
        &self, mode: ClaimMode, node: &str, skip: &[String], grace: Duration,
        after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>> {
        let mut sql = format!(
            "SELECT {CLAIMABLE_FIELDS}
             FROM tasks
             WHERE {CLAIMABLE_STATE} AND {} AND id NOT IN (SELECT value FROM json_each(?))",
            lease_clause(mode)
        );
        let mut binds = vec![
            Bind::Text(Some(node.into())),
            Bind::Text(Some(node.into())),
            Bind::Int(grace.as_millis() as i64),
            Bind::Text(Some(serde_json::to_string(skip)?)),
        ];
        if mode != ClaimMode::Force {
            sql.push_str(" AND ");
            sql.push_str(PIN_CLAUSE);
            binds.push(Bind::Text(Some(node.into())));
            binds.push(Bind::Int(grace.as_millis() as i64));
        }
        if let Some(c) = after {
            sql.push_str(" AND (created_at > ? OR (created_at = ? AND id > ?))");
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Text(Some(c.id.clone())));
        }
        let _ = write!(sql, " ORDER BY created_at, id LIMIT {}", limit.max(1));
        // Assembled from fixed fragments and `?` placeholders only.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in binds {
            q = match b {
                Bind::Text(v) => q.bind(v),
                Bind::Int(v) => q.bind(v),
            };
        }
        let mut out = Vec::new();
        for r in q.fetch_all(&self.pool).await? {
            out.push(Claimable {
                id: r.try_get("id")?,
                state: r.try_get::<String, _>("state")?.parse()?,
                created_at: r.try_get("created_at")?,
                abandoned_pin: r.try_get("abandoned_pin")?,
                pinned_here: r.try_get("pinned_here")?,
                stale: r.try_get("stale")?,
            });
        }
        Ok(out)
    }

    pub(super) async fn sqlite_claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<u32>> {
        // SET's right-hand sides see the row as it was: `claim` is the one
        // being replaced.
        let mut sql = format!(
            "UPDATE tasks SET attempts = attempts + (CASE WHEN claim IS NOT NULL THEN 1 ELSE 0 END),
                claim = ?, claimed_by = ?, lease_until = {} + ?
             WHERE id = ? AND {CLAIMABLE_STATE} AND {}",
            now_ms!(),
            lease_clause(mode)
        );
        if mode != ClaimMode::Force {
            sql.push_str(" AND ");
            sql.push_str(PIN_CLAUSE);
        }
        sql.push_str(" RETURNING attempts");
        let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .bind(lease.token)
            .bind(lease.holder())
            .bind(lease.ttl_ms())
            .bind(id);
        if mode != ClaimMode::Force {
            q = q.bind(lease.node).bind(grace.as_millis() as i64);
        }
        Ok(q.fetch_optional(&self.pool).await?.map(|n| n as u32))
    }

    pub(super) async fn sqlite_renew_claims(
        &self, held: &[Held], ttl: Duration,
    ) -> Result<Vec<Renewal>> {
        let mut out = Vec::with_capacity(held.len());
        for h in held {
            let state: Option<String> = sqlx::query_scalar(concat!(
                "UPDATE tasks SET lease_until = ",
                now_ms!(),
                " + ? WHERE id = ? AND claim = ? RETURNING state"
            ))
            .bind(ttl.as_millis() as i64)
            .bind(&h.task_id)
            .bind(&h.token)
            .fetch_optional(&self.pool)
            .await?;
            out.push(match state {
                Some(s) => Renewal::Held(s.parse()?),
                None => Renewal::Lost,
            });
        }
        Ok(out)
    }

    pub(super) async fn sqlite_release_claims(&self, held: &[Held]) -> Result<u64> {
        let mut released = 0;
        for h in held {
            let res = sqlx::query(concat!(
                "UPDATE tasks SET claim = NULL, claimed_by = NULL, lease_until = ",
                now_ms!(),
                " WHERE id = ? AND claim = ?"
            ))
            .bind(&h.task_id)
            .bind(&h.token)
            .execute(&self.pool)
            .await?;
            released += res.rows_affected();
        }
        Ok(released)
    }
}
