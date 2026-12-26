use std::time::SystemTime;

use async_trait::async_trait;
use surrealdb::types::{Datetime, RecordId};

use apollo_domain::SystemTimeExt;

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::{ClaimRow, EnteredRow, WaitingChangeRow, WaitingRow};
use crate::TaskLease;
use crate::dto::{Claim, EndReason, LineQuery, LineView, WaitingTask};
use crate::error::{Result, StorageError};
use crate::ext::SurrealDatetimeExt;
use crate::store::LineStore;

/// What entered the line in the last 20 s, in front of `$below`. Every write
/// that puts a task into the line sets `lease_until` to now or later, so its
/// index finds them; it is named, or the planner takes another.
const ENTERED: &str = "
    SELECT place, class, time::min(queued_at) AS oldest FROM tasks WITH INDEX tasks_lease
    WHERE state = 'queued' AND lease_until >= time::now() - 20s AND queued_at < $below
        AND (lease_until <= time::now() OR place NOT IN $closed)
        AND cancel_requested = false AND deadline_at > time::now()
        AND (pin IS NONE OR pin IN $pins) AND key NOT IN $skip
    GROUP BY place, class;";

/// Takes the waiting task `$id` when `$guard` holds. Run by
/// [`SurrealStorage::take_if`].
macro_rules! take {
    ($guard:literal) => {
        concat!(
            "UPDATE type::record('tasks', $id) SET claim = $claim, claimed_by = $holder,
                 lease_until = time::now() + $ttl, state = 'processing', started = $started,
                 progressed = false, changes += 1, updated_at = $ts
             WHERE state = 'queued' AND ",
            $guard,
            " RETURN attempts,
                 (IF deadline_at = NONE THEN NONE
                  ELSE time::millis(deadline_at) - time::millis(time::now()) END) AS deadline_in"
        )
    };
}

const TAKE: &str =
    take!("changes = $changes AND cancel_requested = false AND deadline_at > time::now()");

/// `$changes` is `NONE` unless nobody can run the task. A missing end time is
/// guarded explicitly: `NONE <= time::now()` is true.
const TAKE_TO_END: &str = take!(
    "(cancel_requested = true OR (deadline_at != NONE AND deadline_at <= time::now())
      OR changes = $changes)"
);

/// The look at the line `line`, by its number in the query.
fn look_sql(line: usize) -> String {
    // `queued_at >= $after_at` changes no result: without it the index is read
    // from the start of the line on every page.
    format!(
        "SELECT key, kind, judge, revision, queued_at, attempts, changes FROM tasks
         WHERE state = 'queued' AND place = $place{line} AND class = $class{line}
             AND cancel_requested = false AND queued_at >= $after_at{line}
             AND deadline_at > time::now()
             AND ($open{line} OR lease_until <= time::now())
             AND (pin IS NONE OR pin IN $pins)
             AND key NOT IN $skip
             AND (queued_at > $after_at{line}
                  OR (queued_at = $after_at{line} AND key > $after_key{line}))
         ORDER BY queued_at, key LIMIT $page;"
    )
}

impl SurrealStorage {
    /// Runs `sql`, one of the two takes. A take that conflicts with another
    /// write runs again and then finds what that one left.
    async fn take_if(
        &self, sql: &'static str, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
        changes: Option<i64>,
    ) -> Result<Option<Claim>> {
        let taken: Option<ClaimRow> = retry_conflicts(|| async {
            self.db
                .query(sql)
                .bind(("id", task.id.clone()))
                .bind(("claim", lease.token.to_string()))
                .bind(("holder", lease.holder.to_string()))
                .bind(("ttl", lease.ttl))
                .bind(("started", started))
                .bind(("ts", SystemTime::now().unix_secs()))
                .bind(("changes", changes))
                .await?
                .take(0)
        })
        .await?;
        taken.map(Claim::try_from).transpose()
    }
}

#[async_trait]
impl LineStore for SurrealStorage {
    async fn waiting(&self, query: &LineQuery) -> Result<LineView> {
        let bound = query.latest_bound();
        // The time comes first: a bound taken from it is never behind a task
        // that the looks didn't see.
        let mut sql = String::from("RETURN time::now();");
        sql.extend((0..query.lines.len()).map(look_sql));
        if bound.is_some() {
            sql.push_str(ENTERED);
        }
        let mut look = self
            .db
            .query(sql)
            .bind(("pins", query.pins.clone()))
            .bind(("skip", query.skip.clone()))
            .bind(("page", query.page.max(1) as i64))
            .bind(("below", bound.map(Datetime::from_nanos)))
            .bind(("closed", query.closed_places()));
        for (i, line) in query.lines.iter().enumerate() {
            let (after_at, after_key) = line.start.cursor();
            look = look
                .bind((format!("place{i}"), line.place.to_string()))
                .bind((format!("class{i}"), line.class.as_str()))
                .bind((format!("open{i}"), line.open))
                .bind((format!("after_at{i}"), Datetime::from_nanos(after_at)))
                .bind((format!("after_key{i}"), after_key.to_string()));
        }
        let mut answer = look.await?;
        let now = answer
            .take::<Option<Datetime>>(0)?
            .ok_or_else(|| StorageError::Surreal("a look gave no time".into()))?
            .nanos()?;
        let mut tasks = Vec::new();
        for (i, line) in query.lines.iter().enumerate() {
            for row in answer.take::<Vec<WaitingRow>>(i + 1)? {
                tasks.push(row.into_task(line)?);
            }
        }
        let mut entered = Vec::new();
        if bound.is_some() {
            for row in answer.take::<Vec<EnteredRow>>(query.lines.len() + 1)? {
                entered.push((row.place, row.class, row.oldest.nanos()?));
            }
        }
        Ok(LineView::from_stored(query, now, tasks, &entered))
    }

    async fn still_waiting(&self, tasks: &[(String, i64)]) -> Result<Vec<(String, i64)>> {
        let ids: Vec<RecordId> = tasks
            .iter()
            .map(|(id, _)| RecordId::new("tasks", id.as_str()))
            .collect();
        let waiting: Vec<WaitingChangeRow> = self
            .db
            .query("SELECT key, changes FROM $ids WHERE state = 'queued'")
            .bind(("ids", ids))
            .await?
            .take(0)?;
        Ok(waiting
            .into_iter()
            .map(|row| (row.key, row.changes))
            .filter(|task| tasks.contains(task))
            .collect())
    }

    async fn take(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
    ) -> Result<Option<Claim>> {
        let changes = Some(task.changes);
        match self.take_if(TAKE, task, lease, started, changes).await {
            // Someone else is at it.
            Err(StorageError::Contended(_)) => Ok(None),
            taken => taken,
        }
    }

    async fn take_to_end(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>> {
        self.take_if(TAKE_TO_END, task, lease, false, reason.unrunnable_at(task))
            .await
    }
}
