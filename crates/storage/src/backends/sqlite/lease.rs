use std::fmt::Write as _;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::Row;

use apollo_domain::subject::JudgeName;

use super::SqliteStorage;
use super::bind::Bind;
use super::clock::now_ms;
use crate::dto::{Claim, ClaimQuery, Claimable, Held, Renewal};
use crate::error::Result;
use crate::store::LeaseStore;
use crate::{ClaimMode, Lease};

/// Which tasks a claim may take: unfinished ones.
const CLAIMABLE_STATE: &str = "state IN ('queued', 'processing')";

/// The state a claimer or renewer is told: cancelled once a cancel of an
/// unfinished task was requested.
const REPORTED_STATE: &str = "CASE WHEN cancel_requested != 0 AND state IN ('queued', 'processing')
    THEN 'cancelled' ELSE state END";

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
/// ago: not claimable, unless its cancel was requested (finishing it reads no
/// input). Binds: this node, the grace in ms.
const PIN_CLAUSE: &str = concat!(
    "(cancel_requested != 0 OR pin IS NULL OR pin = ?
      OR (lease_until IS NOT NULL AND lease_until < ",
    now_ms!(),
    " - ?))"
);

/// Nobody has held the task for some time, or ever. Binds: that time in ms.
const UNHELD: &str = concat!(
    "((claim IS NULL AND lease_until IS NULL)
        OR (lease_until IS NOT NULL AND lease_until < ",
    now_ms!(),
    " - ?))"
);

const PAST_DEADLINE: &str = concat!("COALESCE(deadline_at < ", now_ms!(), ", 0)");

/// There is room for the task here, or it is due whatever the room. Reads
/// columns `claimable_tasks` selects. Binds: room for interactive and for bulk
/// tasks, the judges with room, the judges configured here.
const ROOM_CLAUSE: &str = "(cancel_requested != 0 OR past_deadline
      OR (kind = 'classify'
          AND ((class = 'interactive' AND ?) OR (class = 'bulk' AND ?)))
      OR (kind = 'judge'
          AND (judge IN (SELECT value FROM json_each(?))
               OR CASE WHEN judge IN (SELECT value FROM json_each(?))
                       THEN half_grace ELSE stale END)))";

#[async_trait]
impl LeaseStore for SqliteStorage {
    fn several_mains(&self) -> bool {
        false
    }

    async fn claimable_tasks(&self, query: &ClaimQuery) -> Result<Vec<Claimable>> {
        // SQLite's WHERE may name the selected columns `past_deadline`,
        // `half_grace` and `stale`.
        let mut sql = format!(
            "SELECT id, created_at, kind, judge, class,
                CASE WHEN cancel_requested != 0 THEN 'cancelled' ELSE state END AS state,
                CASE WHEN cancel_requested = 0 AND pin IS NOT NULL AND pin != ? THEN pin END
                    AS abandoned_pin,
                COALESCE(pin = ?, 0) AS pinned_here,
                {PAST_DEADLINE} AS past_deadline,
                {UNHELD} AS half_grace,
                {UNHELD} AS stale
             FROM tasks
             WHERE {CLAIMABLE_STATE} AND {}
                AND id NOT IN (SELECT value FROM json_each(?))
                AND (cancel_requested != 0 OR past_deadline
                     OR id NOT IN (SELECT value FROM json_each(?)))",
            lease_clause(query.mode)
        );
        let node = || Bind::Text(Some(query.node.clone()));
        let grace_ms = query.grace.as_millis() as i64;
        let mut binds = vec![
            node(),
            node(),
            Bind::Int(grace_ms / 2),
            Bind::Int(grace_ms),
            Bind::Text(Some(serde_json::to_string(&query.running)?)),
            Bind::Text(Some(serde_json::to_string(&query.unrunnable)?)),
        ];
        if query.mode != ClaimMode::Force {
            sql.push_str(" AND ");
            sql.push_str(PIN_CLAUSE);
            binds.extend([node(), Bind::Int(grace_ms)]);
            sql.push_str(" AND ");
            sql.push_str(ROOM_CLAUSE);
            binds.extend([
                Bind::Int(i64::from(query.interactive)),
                Bind::Int(i64::from(query.bulk)),
                Bind::Text(Some(serde_json::to_string(&query.judges_with_room)?)),
                Bind::Text(Some(serde_json::to_string(&query.judges_here)?)),
            ]);
        }
        if let Some(c) = &query.after {
            sql.push_str(" AND (created_at > ? OR (created_at = ? AND id > ?))");
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Text(Some(c.id.clone())));
        }
        // Writing to a String cannot fail.
        let _ = write!(sql, " ORDER BY created_at, id LIMIT {}", query.limit.max(1));
        // Assembled from fixed fragments and `?` placeholders only.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in binds {
            q = match b {
                Bind::Text(v) => q.bind(v),
                Bind::Int(v) => q.bind(v),
            };
        }
        q.fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| {
                Ok(Claimable {
                    id: r.try_get("id")?,
                    state: r.try_get::<String, _>("state")?.parse()?,
                    created_at: r.try_get("created_at")?,
                    kind: r.try_get::<String, _>("kind")?.parse()?,
                    judge: r
                        .try_get::<Option<String>, _>("judge")?
                        .map(JudgeName::try_from)
                        .transpose()?,
                    class: r.try_get::<String, _>("class")?.parse()?,
                    abandoned_pin: r.try_get("abandoned_pin")?,
                    pinned_here: r.try_get("pinned_here")?,
                    past_deadline: r.try_get("past_deadline")?,
                    half_grace: r.try_get("half_grace")?,
                    stale: r.try_get("stale")?,
                })
            })
            .collect()
    }

    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<Claim>> {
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
        sql.push_str(concat!(" RETURNING attempts, deadline_at - ", now_ms!()));
        let mut q = sqlx::query_as::<_, (i64, Option<i64>)>(sqlx::AssertSqlSafe(sql))
            .bind(lease.token)
            .bind(lease.holder())
            .bind(lease.ttl_ms())
            .bind(id);
        if mode != ClaimMode::Force {
            q = q.bind(lease.node).bind(grace.as_millis() as i64);
        }
        q.fetch_optional(&self.pool)
            .await?
            .map(|(attempts, deadline_in_ms)| Claim::from_stored(attempts, deadline_in_ms))
            .transpose()
    }

    async fn renew_claims(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewal>> {
        let sql = format!(
            "UPDATE tasks SET lease_until = {} + ? WHERE id = ? AND claim = ?
             RETURNING {REPORTED_STATE}",
            now_ms!()
        );
        let mut out = Vec::with_capacity(held.len());
        for h in held {
            let state: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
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

    async fn release_claims(&self, held: &[Held]) -> Result<u64> {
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
