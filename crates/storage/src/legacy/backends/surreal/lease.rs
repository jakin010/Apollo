use std::time::Duration;

use super::SurrealStorage;
use super::conflict::jitter_ms;
use super::dto::ClaimableRow;
use crate::error::{Result, StorageError};
use crate::ext::SurrealErrorExt;
use crate::{ClaimMode, Claimable, Held, Lease, Renewal, TaskCursor};

/// Claimable states: unfinished, or cancelled with unfinished items (`$tid`'s,
/// for a claim of one task).
const CLAIMABLE_STATE: &str = "(state IN ['queued', 'processing']
    OR (state = 'cancelled' AND array::len((SELECT VALUE idx FROM item
        WHERE task_id = $tid AND state IN ['queued', 'processing', 'retrying'] LIMIT 1)) > 0))";

/// Pinned to another node, and that node's lease ended less than `$grace`
/// ago: not claimable, unless it's cancelled (finishing it reads no input).
const PIN_OPEN: &str = "(state = 'cancelled' OR pin = NONE OR pin = $node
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

impl SurrealStorage {
    pub(super) async fn surreal_claimable_tasks(
        &self, mode: ClaimMode, node: &str, skip: &[String], grace: Duration,
        after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>> {
        let pin = if mode == ClaimMode::Force {
            "true"
        } else {
            PIN_OPEN
        };
        let cursor = if after.is_some() {
            " AND (created_at > $cur_ts OR (created_at = $cur_ts AND key > $cur_id))"
        } else {
            ""
        };
        let filter = format!(
            "{} AND {pin} AND key NOTINSIDE $skip{cursor}",
            lease_open(mode)
        );
        let fields = "key, state, created_at,
            (IF state != 'cancelled' AND pin != NONE AND pin != $node THEN pin ELSE NONE END)
                AS abandoned_pin,
            (pin = $node) AS pinned_here,
            ((claim = NONE AND lease_until = NONE)
                OR (lease_until != NONE AND lease_until < time::now() - $grace)) AS stale";
        // Unfinished tasks, then cancelled ones with unfinished items (found
        // through those items, not by scanning every cancelled task kept).
        let sql = format!(
            "SELECT {fields} FROM task WHERE state IN ['queued', 'processing'] AND {filter}
                ORDER BY created_at, key LIMIT $limit;
             LET $open = array::distinct((SELECT VALUE task_id FROM item
                WHERE state IN ['queued', 'processing', 'retrying']));
             SELECT {fields} FROM task WHERE state = 'cancelled' AND key INSIDE $open AND {filter}
                ORDER BY created_at, key LIMIT $limit;"
        );
        let (cur_ts, cur_id) = after.map_or((0, String::new()), |c| (c.created_at, c.id.clone()));
        let mut resp = self
            .db
            .query(sql)
            .bind(("node", node.to_string()))
            .bind(("skip", skip.to_vec()))
            .bind(("grace", grace))
            .bind(("cur_ts", cur_ts))
            .bind(("cur_id", cur_id))
            .bind(("limit", limit.max(1) as i64))
            .await?;
        let mut rows: Vec<ClaimableRow> = resp.take(0)?;
        let cancelled: Vec<ClaimableRow> = resp.take(2)?;
        rows.extend(cancelled);
        rows.sort_by(|a, b| (a.created_at, &a.key).cmp(&(b.created_at, &b.key)));
        rows.truncate(limit.max(1));
        rows.into_iter()
            .map(|r| {
                Ok(Claimable {
                    id: r.key,
                    state: r.state.parse()?,
                    created_at: r.created_at,
                    abandoned_pin: r.abandoned_pin,
                    pinned_here: r.pinned_here,
                    stale: r.stale,
                })
            })
            .collect()
    }

    pub(super) async fn surreal_claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<u32>> {
        let pin = if mode == ClaimMode::Force {
            "true"
        } else {
            PIN_OPEN
        };
        // SET's right-hand sides see the record as it was: `claim` is the one
        // being replaced.
        let sql = format!(
            "UPDATE type::record('task', $tid) SET
                attempts += IF claim != NONE THEN 1 ELSE 0 END,
                claim = $claim, claimed_by = $holder, lease_until = time::now() + $ttl
             WHERE {CLAIMABLE_STATE} AND {} AND {pin}
             RETURN VALUE attempts",
            lease_open(mode)
        );
        let mut resp = self
            .db
            .query(sql)
            .bind(("tid", id.to_string()))
            .bind(("claim", lease.token.to_string()))
            .bind(("holder", lease.holder()))
            .bind(("ttl", lease.ttl))
            .bind(("node", lease.node.to_string()))
            .bind(("grace", grace))
            .await?;
        let attempts: Vec<i64> = resp.take(0)?;
        Ok(attempts.first().map(|&n| n as u32))
    }

    pub(super) async fn surreal_renew_claims(
        &self, held: &[Held], ttl: Duration,
    ) -> Result<Vec<Renewal>> {
        // One statement per claim: each runs (and may conflict) on its own.
        let mut out = Vec::with_capacity(held.len());
        for chunk in held.chunks(64) {
            let sql: String = (0..chunk.len())
                .map(|i| {
                    format!(
                        "UPDATE type::record('task', $id{i}) SET lease_until = time::now() + $ttl
                         WHERE claim = $tok{i} RETURN VALUE state;"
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

    pub(super) async fn surreal_release_claims(&self, held: &[Held]) -> Result<u64> {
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
                            "UPDATE type::record('task', $id{i})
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
            if tries == 5 {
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
