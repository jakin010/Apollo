use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use surrealdb::engine::any::Any;
use surrealdb::method::Query;
use surrealdb::types::{Datetime, RecordId, Value};

use apollo_domain::subject::JudgeName;
use apollo_domain::{Input, SystemTimeExt};

use super::SurrealStorage;
use super::clean_up::{
    CANCELLED_WAITING, LAPSED, OVERDUE_HELD, OVERDUE_WAITING, RETIE_ALL, TIED_TO_GONE,
    WAITING_KINDS, WAITING_OF,
};
use super::conflict::retry_conflicts;
use super::counts::{
    COUNT_HELD_BY, COUNT_NEXT_LINE, POSITION, UNFINISHED_OF, UNFINISHED_UPLOADS, UPLOADS_OF,
    WAITING_OF_JUDGE,
};
use super::dto::{
    ClaimRow, EnteredRow, FoundClaimRow, FoundWaitingRow, RenewedRow, UploadRow, WaitingChangeRow,
    WaitingCountRow, WaitingKindRow, WaitingRow,
};
use crate::dto::{
    Claim, EndReason, Found, FoundCursor, FreeEnd, Freed, Held, HeldClaim, LapsedTask, LineQuery,
    LineView, OverdueTask, Renewed, TiedTask, WaitingCount, WaitingKind, WaitingTask,
};
use crate::error::{Result, StorageError};
use crate::ext::{IndexedResultsExt, InputExt, StoredIntExt, SurrealDatetimeExt, SurrealErrorExt};
use crate::store::LineStore;
use crate::{Holder, Lease};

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

const START: &str = "UPDATE type::record('tasks', $id) SET started = true
    WHERE claim = $claim AND state = 'processing' RETURN VALUE key";

/// Frees a held task, or says why not. `$crash` is whether it can be a crash,
/// `$lapsed` whether its claim must have lapsed, `$hand_over` whether it is a
/// hand-over. One block, so the check and the write are one transaction. A
/// missing `lease_until` is guarded explicitly: `NONE < $now` is true.
const FREE: &str = "{
    LET $now = time::now();
    LET $task = (SELECT started, progressed, attempts, cancel_requested
        FROM ONLY type::record('tasks', $id)
        WHERE claim = $claim AND state = 'processing'
            AND (!$lapsed OR (lease_until != NONE AND lease_until < $now)));
    IF $task = NONE { RETURN 'not_held' };
    IF $hand_over AND $task.cancel_requested { RETURN 'cancel_requested' };
    LET $crashed = $crash AND $task.started AND !$task.progressed;
    IF $crashed AND $task.attempts >= 2 { RETURN 'third_crash' };
    UPDATE type::record('tasks', $id) SET claim = NONE, claimed_by = NONE, state = 'queued',
        place = $place, lease_until = $now + $head_start,
        attempts = IF $task.progressed { 0 } ELSE IF $crashed { $task.attempts + 1 }
            ELSE { $task.attempts },
        started = false, progressed = false, changes += 1, updated_at = $ts RETURN NONE;
    RETURN 'freed';
}";

const MOVE_CLAIM: &str = "UPDATE type::record('tasks', $id) SET claim = $new_claim,
        claimed_by = $holder, lease_until = time::now() + $ttl, started = false,
        changes += 1, updated_at = $ts
    WHERE claim = $claim AND state = 'processing' RETURN VALUE key";

/// Renews the claim `claim`, by its number in the call.
fn renew_sql(claim: usize) -> String {
    format!(
        "UPDATE type::record('tasks', $id{claim}) SET lease_until = time::now() + $ttl
         WHERE claim = $claim{claim} AND state = 'processing'
         RETURN cancel_requested AS cancelled,
             (deadline_at != NONE AND deadline_at <= time::now()) AS overdue;"
    )
}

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
        &self, sql: &'static str, task: &WaitingTask, lease: &Lease<'_>, started: bool,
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

    /// The files that `query`, one of the two for uploads, gives.
    async fn upload_paths(query: Query<'_, Any>) -> Result<Vec<PathBuf>> {
        let inputs: Vec<UploadRow> = query.await?.take(0)?;
        inputs
            .iter()
            .map(|input| Input::stored_upload(&input.task_id, &input.spec_json))
            .collect()
    }
}

#[async_trait]
impl LineStore for SurrealStorage {
    fn several_mains(&self) -> bool {
        true
    }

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
        let mut rows = Vec::with_capacity(query.lines.len());
        for (i, line) in query.lines.iter().enumerate() {
            let found = answer.take::<Vec<Value>>(i + 1)?;
            let found = found.into_iter().map(|row| WaitingRow::read(row, line));
            rows.push(found.collect::<Result<_>>()?);
        }
        let mut entered = Vec::new();
        if bound.is_some() {
            for row in answer.take::<Vec<EnteredRow>>(query.lines.len() + 1)? {
                entered.push((row.place, row.class, row.oldest.nanos()?));
            }
        }
        Ok(LineView::from_stored(
            query, now, rows, &entered, &self.unread,
        ))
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
        &self, task: &WaitingTask, lease: &Lease<'_>, started: bool,
    ) -> Result<Option<Claim>> {
        let changes = Some(task.changes);
        match self.take_if(TAKE, task, lease, started, changes).await {
            // Someone else is at it.
            Err(StorageError::Contended(_)) => Ok(None),
            taken => taken,
        }
    }

    async fn take_to_end(
        &self, task: &WaitingTask, lease: &Lease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>> {
        self.take_if(TAKE_TO_END, task, lease, false, reason.unrunnable_at(task))
            .await
    }

    async fn renew(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewed>> {
        // One statement per claim: each runs, and may fail, on its own.
        let mut renewed = Vec::with_capacity(held.len());
        for chunk in held.chunks(64) {
            let sql: String = (0..chunk.len()).map(renew_sql).collect();
            let mut renewal = self.db.query(sql).bind(("ttl", ttl));
            for (i, claim) in chunk.iter().enumerate() {
                renewal = renewal
                    .bind((format!("id{i}"), claim.task_id.clone()))
                    .bind((format!("claim{i}"), claim.token.clone()));
            }
            let mut answer = renewal.await?;
            for (i, claim) in chunk.iter().enumerate() {
                renewed.push(match answer.take::<Option<RenewedRow>>(i) {
                    Ok(row) => row.map_or(Renewed::Lost, Renewed::from),
                    Err(error) => {
                        if !error.is_conflict() {
                            tracing::warn!(task = %claim.task_id, %error, "renewing a claim failed");
                        }
                        Renewed::Unknown
                    }
                });
            }
        }
        Ok(renewed)
    }

    async fn start(&self, id: &str, token: &str) -> Result<bool> {
        let started: Option<String> = retry_conflicts(|| async {
            self.db
                .query(START)
                .bind(("id", id.to_string()))
                .bind(("claim", token.to_string()))
                .await?
                .take(0)
        })
        .await?;
        Ok(started.is_some())
    }

    async fn free(&self, id: &str, token: &str, freed: &Freed) -> Result<FreeEnd> {
        let why = freed.why;
        let word: Option<String> = retry_conflicts(|| async {
            self.db
                .query(FREE)
                .bind(("id", id.to_string()))
                .bind(("claim", token.to_string()))
                .bind(("crash", why.is_crash()))
                .bind(("lapsed", why.is_lapse()))
                .bind(("hand_over", why.is_hand_over()))
                .bind(("place", freed.place.to_string()))
                .bind(("head_start", freed.head_start))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .take(0)
        })
        .await?;
        let word =
            word.ok_or_else(|| StorageError::Surreal("freeing a task gave no answer".into()))?;
        FreeEnd::from_stored(&word)
    }

    async fn move_claim(&self, id: &str, token: &str, lease: &Lease<'_>) -> Result<bool> {
        let moved: Option<String> = retry_conflicts(|| async {
            self.db
                .query(MOVE_CLAIM)
                .bind(("id", id.to_string()))
                .bind(("claim", token.to_string()))
                .bind(("new_claim", lease.token.to_string()))
                .bind(("holder", lease.holder.to_string()))
                .bind(("ttl", lease.ttl))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .take(0)
        })
        .await?;
        Ok(moved.is_some())
    }

    async fn lapsed(&self, after: Option<&FoundCursor>, limit: usize) -> Result<Found<LapsedTask>> {
        let rows = self
            .page::<FoundClaimRow, _>(LAPSED, (), after, limit)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn overdue(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<OverdueTask>> {
        let grace = OverdueTask::HOLDER_GRACE;
        let waiting = self
            .page::<FoundWaitingRow, _>(OVERDUE_WAITING, (), after, limit)
            .await?;
        let held = self
            .page::<FoundClaimRow, _>(OVERDUE_HELD, grace, after, limit)
            .await?;
        Ok(Found::from_both(waiting, held, limit, &self.unread))
    }

    async fn cancelled_waiting(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>> {
        let rows = self
            .page::<FoundWaitingRow, _>(CANCELLED_WAITING, (), after, limit)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn waiting_kinds(&self) -> Result<Vec<WaitingKind>> {
        let rows: Vec<WaitingKindRow> = self.db.query(WAITING_KINDS).await?.take_rows(0)?;
        let rows = rows
            .into_iter()
            .map(|row| (row.kind, row.judge, row.revision));
        Ok(WaitingKind::all_from_stored(rows))
    }

    async fn waiting_of(
        &self, revision: &str, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>> {
        let rows = self
            .page::<FoundWaitingRow, _>(WAITING_OF, revision.to_string(), after, limit)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn tied_to_gone(
        &self, alive: &[String], after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<TiedTask>> {
        let rows = self
            .page::<FoundWaitingRow, _>(TIED_TO_GONE, alive.to_vec(), after, limit)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn held_by_mains(&self) -> Result<Vec<HeldClaim>> {
        self.held_by_any(Holder::texts_of_mains()).await
    }

    async fn retie_all(&self, name: &str) -> Result<u64> {
        let tied: Option<i64> = retry_conflicts(|| async {
            self.db
                .query(RETIE_ALL)
                .bind(("name", name.to_string()))
                .await?
                .take(0)
        })
        .await?;
        tied.ok_or_else(|| StorageError::Surreal("tying the tasks anew gave no number".into()))?
            .stored()
    }

    async fn waiting_counts(&self, limit: u32) -> Result<Vec<WaitingCount>> {
        let mut counts = Vec::new();
        let mut last = (String::new(), String::new());
        loop {
            let mut response = self
                .db
                .query(COUNT_NEXT_LINE)
                .bind(("last_place", last.0))
                .bind(("last_class", last.1))
                .bind(("most", WaitingCount::most(limit)))
                .await?
                .check()?;
            let value = response.num_statements().saturating_sub(2);
            let row: Option<WaitingCountRow> = response.take(value)?;
            let Some(row) = row else {
                return Ok(counts);
            };
            last = (row.place, row.class);
            let count =
                WaitingCount::from_stored(&last, row.tasks, row.judge_tasks, row.oldest_age_ms)?;
            counts.extend(count);
        }
    }

    async fn unfinished_of(&self, judge: &JudgeName, limit: u32) -> Result<u32> {
        Self::number(
            self.db
                .query(UNFINISHED_OF)
                .bind(("judge", judge.as_str().to_string()))
                .bind(("most", WaitingCount::most(limit))),
        )
        .await
    }

    async fn waiting_of_judge(&self, judge: &JudgeName, limit: u32) -> Result<u32> {
        Self::number(
            self.db
                .query(WAITING_OF_JUDGE)
                .bind(("judge", judge.as_str().to_string()))
                .bind(("most", WaitingCount::most(limit))),
        )
        .await
    }

    async fn held_by(&self, name: &str) -> Result<u32> {
        let holders = Holder::texts_of_helper(name);
        Self::number(
            self.db
                .query(COUNT_HELD_BY)
                .bind(("from", holders.start))
                .bind(("to", holders.end)),
        )
        .await
    }

    async fn claims_of(&self, name: &str) -> Result<Vec<HeldClaim>> {
        self.held_by_any(Holder::texts_of_helper(name)).await
    }

    async fn position(&self, id: &str) -> Result<u32> {
        Self::number(
            self.db
                .query(POSITION)
                .bind(("id", id.to_string()))
                .bind(("most", WaitingTask::LAST_POSITION)),
        )
        .await
    }

    async fn uploads_of(&self, name: &str) -> Result<Vec<PathBuf>> {
        Self::upload_paths(self.db.query(UPLOADS_OF).bind(("name", name.to_string()))).await
    }

    async fn unfinished_uploads(&self) -> Result<Vec<PathBuf>> {
        Self::upload_paths(self.db.query(UNFINISHED_UPLOADS)).await
    }
}
