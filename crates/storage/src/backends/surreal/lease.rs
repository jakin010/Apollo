use std::time::Duration;

use async_trait::async_trait;

use apollo_domain::subject::JudgeName;

use super::SurrealStorage;
use super::conflict::{jitter_ms, retry_conflicts};
use super::dto::{ClaimRow, ClaimableRow};
use crate::dto::{Claim, ClaimQuery, Claimable, Held, Renewal};
use crate::error::{Result, StorageError};
use crate::ext::SurrealErrorExt;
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

/// The deadline has passed. A missing one is guarded explicitly, as in
/// [`lease_open`].
const PAST_DEADLINE: &str = "(deadline_at != NONE AND deadline_at < time::now())";

/// Nobody has held the task for the bound duration `grace` names, or ever.
fn unheld(grace: &str) -> String {
    format!(
        "((claim = NONE AND lease_until = NONE)
          OR (lease_until != NONE AND lease_until < time::now() - {grace}))"
    )
}

/// A task stored before classes is interactive.
const CLASS: &str = "(class ?? 'interactive')";

/// Whether there is room for the task here, or it is due whatever the room;
/// not asked for [`ClaimMode::Force`].
fn room_open(mode: ClaimMode) -> String {
    match mode {
        ClaimMode::Force => "true".into(),
        ClaimMode::Open | ClaimMode::Expired => format!(
            "(cancel_requested = true OR {PAST_DEADLINE}
              OR (kind = 'classify'
                  AND (({CLASS} = 'interactive' AND $interactive) OR ({CLASS} = 'bulk' AND $bulk)))
              OR (kind = 'judge'
                  AND (judge INSIDE $judges_with_room
                       OR (judge INSIDE $judges_here AND {})
                       OR (judge NOTINSIDE $judges_here AND {}))))",
            unheld("$half_grace"),
            unheld("$grace")
        ),
    }
}

/// Tries of a hand-back that keeps failing.
const RELEASE_TRIES: u64 = 5;

#[async_trait]
impl LeaseStore for SurrealStorage {
    fn several_mains(&self) -> bool {
        true
    }

    async fn claimable_tasks(&self, query: &ClaimQuery) -> Result<Vec<Claimable>> {
        let cursor = if query.after.is_some() {
            " AND (created_at > $cur_ts OR (created_at = $cur_ts AND key > $cur_id))"
        } else {
            ""
        };
        let sql = format!(
            "SELECT key, created_at, kind, judge, {CLASS} AS class,
                (IF cancel_requested = true THEN 'cancelled' ELSE state END) AS state,
                (IF cancel_requested != true AND pin != NONE AND pin != $node THEN pin ELSE NONE END)
                    AS abandoned_pin,
                (pin = $node) AS pinned_here,
                {PAST_DEADLINE} AS past_deadline,
                {} AS half_grace,
                {} AS stale
             FROM tasks
             WHERE {CLAIMABLE_STATE} AND {} AND {} AND {}
                AND key NOTINSIDE $running
                AND (cancel_requested = true OR {PAST_DEADLINE} OR key NOTINSIDE $unrunnable){cursor}
             ORDER BY created_at, key LIMIT $limit",
            unheld("$half_grace"),
            unheld("$grace"),
            lease_open(query.mode),
            pin_open(query.mode),
            room_open(query.mode)
        );
        let names = |judges: &[JudgeName]| -> Vec<String> {
            judges.iter().map(ToString::to_string).collect()
        };
        let (cur_ts, cur_id) = query
            .after
            .as_ref()
            .map_or((0, String::new()), |c| (c.created_at, c.id.clone()));
        let rows: Vec<ClaimableRow> = self
            .db
            .query(sql)
            .bind(("node", query.node.clone()))
            .bind(("running", query.running.clone()))
            .bind(("unrunnable", query.unrunnable.clone()))
            .bind(("grace", query.grace))
            .bind(("half_grace", query.grace / 2))
            .bind(("interactive", query.interactive))
            .bind(("bulk", query.bulk))
            .bind(("judges_with_room", names(&query.judges_with_room)))
            .bind(("judges_here", names(&query.judges_here)))
            .bind(("cur_ts", cur_ts))
            .bind(("cur_id", cur_id))
            .bind(("limit", query.limit.max(1) as i64))
            .await?
            .take(0)?;
        rows.into_iter().map(Claimable::try_from).collect()
    }

    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<Claim>> {
        // SET's right-hand sides see the record as it was: `claim` is the one
        // being replaced. A claim that conflicts with another runs again and
        // then finds the task claimed.
        let sql = format!(
            "UPDATE type::record('tasks', $id) SET
                attempts += IF claim != NONE THEN 1 ELSE 0 END,
                claim = $claim, claimed_by = $holder, lease_until = time::now() + $ttl
             WHERE {CLAIMABLE_STATE} AND {} AND {}
             RETURN attempts,
                (IF deadline_at = NONE THEN NONE
                 ELSE time::millis(deadline_at) - time::millis(time::now()) END) AS deadline_in",
            lease_open(mode),
            pin_open(mode)
        );
        let claimed: Option<ClaimRow> = retry_conflicts(|| async {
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
        claimed.map(Claim::try_from).transpose()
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
