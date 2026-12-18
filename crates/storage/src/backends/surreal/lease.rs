use std::time::Duration;

use async_trait::async_trait;

use super::SurrealStorage;
use super::conflict::{jitter_ms, retry_conflicts};
use super::dto::ClaimableRow;
use crate::dto::{Claimable, Held, Renewal, TaskCursor};
use crate::error::{Result, StorageError};
use crate::ext::{StoredIntExt, SurrealErrorExt};
use crate::store::LeaseStore;
use crate::{ClaimMode, Lease};

/// Which tasks a claim may take: unfinished ones.
const CLAIMABLE_STATE: &str = "state IN ['queued', 'processing']";

/// The state a claimer or renewer is told: cancelled once a cancel of an
/// unfinished task was requested.
const REPORTED_STATE: &str = "IF cancel_requested = true AND state IN ['queued', 'processing']
    THEN 'cancelled' ELSE state END";

/// Pinned to another node, and that node's lease ended less than `$grace`
/// ago: not claimable, unless its cancel was requested (finishing it reads no
/// input).
const PIN_OPEN: &str = "(cancel_requested = true OR pin = NONE OR pin = $node
    OR (lease_until != NONE AND lease_until < time::now() - $grace))";

/// The lease condition for `mode`. A missing `lease_until` is guarded
/// explicitly: `NONE < time::now()` is true.
fn lease_open(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "true",
        ClaimMode::Open => "claim = NONE",
        ClaimMode::Expired => {
            "(claim = NONE OR (lease_until != NONE AND lease_until < time::now()))"
        }
    }
}

/// The pin condition for `mode`: none for [`ClaimMode::Force`].
fn pin_open(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "true",
        ClaimMode::Open | ClaimMode::Expired => PIN_OPEN,
    }
}

/// Tries of a hand-back that keeps failing.
const RELEASE_TRIES: u64 = 5;

#[async_trait]
impl LeaseStore for SurrealStorage {
    fn shared(&self) -> bool {
        true
    }

    async fn claimable_tasks(
        &self, mode: ClaimMode, node: &str, skip: &[String], grace: Duration,
        after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>> {
        let cursor = if after.is_some() {
            " AND (created_at > $cur_ts OR (created_at = $cur_ts AND key > $cur_id))"
        } else {
            ""
        };
        let sql = format!(
            "SELECT key, created_at,
                (IF cancel_requested = true THEN 'cancelled' ELSE state END) AS state,
                (IF cancel_requested != true AND pin != NONE AND pin != $node THEN pin ELSE NONE END)
                    AS abandoned_pin,
                (pin = $node) AS pinned_here,
                ((claim = NONE AND lease_until = NONE)
                    OR (lease_until != NONE AND lease_until < time::now() - $grace)) AS stale
             FROM tasks
             WHERE {CLAIMABLE_STATE} AND {} AND {} AND key NOTINSIDE $skip{cursor}
             ORDER BY created_at, key LIMIT $limit",
            lease_open(mode),
            pin_open(mode)
        );
        let (cur_ts, cur_id) = after.map_or((0, String::new()), |c| (c.created_at, c.id.clone()));
        let rows: Vec<ClaimableRow> = self
            .db
            .query(sql)
            .bind(("node", node.to_string()))
            .bind(("skip", skip.to_vec()))
            .bind(("grace", grace))
            .bind(("cur_ts", cur_ts))
            .bind(("cur_id", cur_id))
            .bind(("limit", limit.max(1) as i64))
            .await?
            .take(0)?;
        rows.into_iter().map(Claimable::try_from).collect()
    }

    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<u32>> {
        // SET's right-hand sides see the record as it was: `claim` is the one
        // being replaced. A claim that conflicts with another runs again and
        // then finds the task claimed.
        let sql = format!(
            "UPDATE type::record('tasks', $id) SET
                attempts += IF claim != NONE THEN 1 ELSE 0 END,
                claim = $claim, claimed_by = $holder, lease_until = time::now() + $ttl
             WHERE {CLAIMABLE_STATE} AND {} AND {}
             RETURN VALUE attempts",
            lease_open(mode),
            pin_open(mode)
        );
        let attempts: Vec<i64> = retry_conflicts(|| async {
            self.db
                .query(sql.as_str())
                .bind(("id", id.to_string()))
                .bind(("claim", lease.token.to_string()))
                .bind(("holder", lease.holder()))
                .bind(("ttl", lease.ttl))
                .bind(("node", lease.node.to_string()))
                .bind(("grace", grace))
                .await?
                .take(0)
        })
        .await?;
        attempts.first().map(|&n| n.stored()).transpose()
    }

    async fn renew_claims(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewal>> {
        // One statement per claim: each runs (and may conflict) on its own.
        let mut out = Vec::with_capacity(held.len());
        for chunk in held.chunks(64) {
            let sql: String = (0..chunk.len())
                .map(|i| {
                    format!(
                        "UPDATE type::record('tasks', $id{i}) SET lease_until = time::now() + $ttl
                         WHERE claim = $tok{i} RETURN VALUE {REPORTED_STATE};"
                    )
                })
                .collect();
            let mut q = self.db.query(sql).bind(("ttl", ttl));
            for (i, h) in chunk.iter().enumerate() {
                q = q
                    .bind((format!("id{i}"), h.task_id.clone()))
                    .bind((format!("tok{i}"), h.token.clone()));
            }
            let mut resp = q.await?;
            for (i, h) in chunk.iter().enumerate() {
                out.push(match resp.take::<Vec<String>>(i) {
                    Ok(states) => match states.first() {
                        Some(s) => Renewal::Held(s.parse()?),
                        None => Renewal::Lost,
                    },
                    Err(e) => {
                        if !e.is_conflict() {
                            tracing::warn!(task = %h.task_id, error = %e, "renewing a claim failed");
                        }
                        Renewal::Unknown
                    }
                });
            }
        }
        Ok(out)
    }

    async fn release_claims(&self, held: &[Held]) -> Result<u64> {
        // One statement per claim. One that fails (a write conflict with a
        // late renewal of the same task, say) is tried again; any still
        // failing makes the whole call fail, so the caller keeps them.
        let mut released = 0;
        let mut pending: Vec<&Held> = held.iter().collect();
        for tries in 1u64.. {
            let mut failed = Vec::new();
            let mut last_error = None;
            for chunk in pending.chunks(64) {
                let sql: String = (0..chunk.len())
                    .map(|i| {
                        format!(
                            "UPDATE type::record('tasks', $id{i})
                             SET claim = NONE, claimed_by = NONE, lease_until = time::now()
                             WHERE claim = $tok{i} RETURN VALUE key;"
                        )
                    })
                    .collect();
                let mut q = self.db.query(sql);
                for (i, h) in chunk.iter().enumerate() {
                    q = q
                        .bind((format!("id{i}"), h.task_id.clone()))
                        .bind((format!("tok{i}"), h.token.clone()));
                }
                let mut resp = q.await?;
                for (i, h) in chunk.iter().enumerate() {
                    match resp.take::<Vec<String>>(i) {
                        Ok(keys) if !keys.is_empty() => released += 1,
                        Ok(_) => {}
                        Err(e) => {
                            failed.push(*h);
                            last_error = Some(e);
                        }
                    }
                }
            }
            if failed.is_empty() {
                break;
            }
            if tries == RELEASE_TRIES {
                return Err(StorageError::Surreal(format!(
                    "handing back {} of {} claims kept failing{}",
                    failed.len(),
                    held.len(),
                    last_error.map_or_else(String::new, |e| format!(": {e}"))
                )));
            }
            tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
            pending = failed;
        }
        Ok(released)
    }
}
