use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::place::Place;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;
use apollo_domain::{Input, SystemTimeExt};

use super::SqliteStorage;
use super::bind::Bind;
use super::clean_up::{
    CANCELLED_WAITING, LAPSED, OVERDUE_HELD, OVERDUE_WAITING, RETIE_ALL, TIED_TO_GONE,
    WAITING_KINDS, WAITING_OF, claim_from, lapsed_from, tied_from, waiting_from,
};
use super::clock::now_ms;
use super::counts::{
    COUNT_HELD_BY, POSITION, UNFINISHED_OF, UNFINISHED_UPLOADS, UPLOADS_OF, WAITING_OF_JUDGE,
};
use crate::dto::{
    Claim, EndReason, Found, FoundCursor, FreeEnd, Freed, Held, HeldClaim, LapsedTask, LineQuery,
    LineView, OverdueTask, Renewed, TiedTask, WaitingCount, WaitingKind, WaitingTask,
};
use crate::error::Result;
use crate::ext::{InputExt, StoredIntExt};
use crate::store::LineStore;
use crate::{Holder, Lease};

/// What entered the line in the last 20 s, in front of ?3. Every write that
/// puts a task into the line sets `lease_until` to now or later, so its index
/// finds them; it is named, or the planner takes another. Binds: the pins and
/// the ids to skip as in [`look_sql`], the bound, the closed places.
pub(super) const ENTERED: &str = concat!(
    "SELECT place, class, MIN(queued_at) FROM tasks INDEXED BY idx_tasks_lease
     WHERE state = 'queued' AND lease_until >= ",
    now_ms!(),
    " - 20000 AND queued_at < ?3
       AND (lease_until <= ",
    now_ms!(),
    " OR place NOT IN (SELECT value FROM json_each(?4)))
       AND cancel_requested = 0 AND deadline_at > ",
    now_ms!(),
    " AND (pin IS NULL OR pin IN (SELECT value FROM json_each(?1)))
       AND id NOT IN (SELECT value FROM json_each(?2))
     GROUP BY place, class"
);

/// The `+` keeps `state` from being looked up in an index, which would read
/// every waiting task.
pub(super) const STILL_WAITING: &str = "SELECT id, changes FROM tasks
    WHERE id IN (SELECT value FROM json_each(?)) AND +state = 'queued'";

/// Takes the waiting task ?6 when `$guard` holds. Run by
/// [`SqliteStorage::take_if`].
macro_rules! take {
    ($($guard:expr),+) => {
        concat!(
            "UPDATE tasks SET claim = ?1, claimed_by = ?2, lease_until = ",
            now_ms!(),
            " + ?3, state = 'processing', started = ?4, progressed = 0,
                changes = changes + 1, updated_at = ?5
             WHERE id = ?6 AND state = 'queued' AND ",
            $($guard),+,
            " RETURNING attempts, deadline_at - ",
            now_ms!()
        )
    };
}

const TAKE: &str = take!(
    "changes = ?7 AND cancel_requested = 0 AND deadline_at > ",
    now_ms!()
);

/// ?7 is `NULL` unless nobody can run the task.
const TAKE_TO_END: &str = take!(
    "(cancel_requested = 1 OR deadline_at <= ",
    now_ms!(),
    " OR changes = ?7)"
);

/// The claim ?2 of the task ?1.
macro_rules! held {
    () => {
        "id = ?1 AND claim = ?2 AND state = 'processing'"
    };
}

pub(super) const RENEW: &str = concat!(
    "UPDATE tasks SET lease_until = ",
    now_ms!(),
    " + ?3 WHERE ",
    held!(),
    " RETURNING cancel_requested, COALESCE(deadline_at <= ",
    now_ms!(),
    ", 0)"
);

const START: &str = concat!("UPDATE tasks SET started = 1 WHERE ", held!());

/// Whether a crash (?3) would be the third in a row.
macro_rules! third_crash {
    () => {
        "(?3 = 1 AND started = 1 AND progressed = 0 AND attempts >= 2)"
    };
}

/// Whether the claim may count as lapsed, if it has to have (?4).
macro_rules! lapsed {
    () => {
        concat!("(?4 = 0 OR lease_until < ", now_ms!(), ")")
    };
}

/// Frees a held task. ?3 is whether it can be a crash, ?4 whether its claim
/// must have lapsed, ?5 whether it is a hand-over.
pub(super) const FREE: &str = concat!(
    "UPDATE tasks SET claim = NULL, claimed_by = NULL, state = 'queued', place = ?6,
        lease_until = ",
    now_ms!(),
    " + ?7,
        attempts = CASE WHEN progressed = 1 THEN 0
                        WHEN ?3 = 1 AND started = 1 THEN attempts + 1
                        ELSE attempts END,
        started = 0, progressed = 0, changes = changes + 1, updated_at = ?8
     WHERE ",
    held!(),
    " AND ",
    lapsed!(),
    " AND NOT ",
    third_crash!(),
    " AND (?5 = 0 OR cancel_requested = 0)"
);

/// Why [`FREE`] changed nothing, with the same first five binds. No row is
/// "not held". So is a claim that lapsed only since: the next look finds it.
pub(super) const NOT_FREED: &str = concat!(
    "SELECT CASE WHEN ?5 = 1 AND cancel_requested = 1 THEN 'cancel_requested'
                 WHEN ",
    third_crash!(),
    " THEN 'third_crash' ELSE 'not_held' END
     FROM tasks WHERE ",
    held!(),
    " AND ",
    lapsed!()
);

const MOVE_CLAIM: &str = concat!(
    "UPDATE tasks SET claim = ?3, claimed_by = ?4, lease_until = ",
    now_ms!(),
    " + ?5, started = 0, changes = changes + 1, updated_at = ?6 WHERE ",
    held!()
);

/// The look at `lines` lines. Binds: the pins, the ids to skip, the page, then
/// per line its place, class, whether it is open, and the position and id
/// behind which it starts.
pub(super) fn look_sql(lines: usize) -> String {
    // `state = 'queued'` stays a literal, or the index of the line isn't used.
    // The outer `SELECT` is for `ORDER BY`, which a part of a `UNION` can't have.
    let look = |line: usize| {
        let bind = |n: usize| 4 + 5 * line + n;
        format!(
            "SELECT * FROM (
                SELECT {line} AS line, id, kind, judge, revision, queued_at, attempts, changes
                FROM tasks
                WHERE state = 'queued' AND place = ?{} AND class = ?{} AND cancel_requested = 0
                  AND deadline_at > {now}
                  AND (?{} = 1 OR lease_until <= {now})
                  AND (pin IS NULL OR pin IN (SELECT value FROM json_each(?1)))
                  AND id NOT IN (SELECT value FROM json_each(?2))
                  AND (queued_at, id) > (?{}, ?{})
                ORDER BY queued_at, id LIMIT ?3)",
            bind(0),
            bind(1),
            bind(2),
            bind(3),
            bind(4),
            now = now_ms!(),
        )
    };
    (0..lines).map(look).collect::<Vec<_>>().join(" UNION ALL ")
}

impl SqliteStorage {
    /// Runs `sql`, one of the two takes.
    async fn take_if(
        &self, sql: &'static str, task: &WaitingTask, lease: &Lease<'_>, started: bool,
        changes: Option<i64>,
    ) -> Result<Option<Claim>> {
        sqlx::query_as::<_, (i64, Option<i64>)>(sql)
            .bind(lease.token)
            .bind(lease.holder.to_string())
            .bind(lease.ttl_ms())
            .bind(started)
            .bind(SystemTime::now().unix_secs())
            .bind(&task.id)
            .bind(changes)
            .fetch_optional(&self.pool)
            .await?
            .map(|(attempts, deadline_in_ms)| Claim::from_stored(attempts, deadline_in_ms))
            .transpose()
    }
}

#[async_trait]
impl LineStore for SqliteStorage {
    fn several_mains(&self) -> bool {
        false
    }

    async fn waiting(&self, query: &LineQuery) -> Result<LineView> {
        let mut db = self.pool.acquire().await?;
        let now: i64 = sqlx::query_scalar(concat!("SELECT ", now_ms!()))
            .fetch_one(&mut *db)
            .await?;
        let pins = serde_json::to_string(&query.pins)?;
        let skip = serde_json::to_string(&query.skip)?;
        let mut rows: Vec<Vec<_>> = query.lines.iter().map(|_| Vec::new()).collect();
        if !query.lines.is_empty() {
            // Assembled from fixed fragments and numbers only.
            let sql = sqlx::AssertSqlSafe(look_sql(query.lines.len()));
            let mut look = sqlx::query(sql)
                .bind(&pins)
                .bind(&skip)
                .bind(query.page.max(1) as i64);
            for line in &query.lines {
                let (after_at, after_id) = line.start.cursor();
                look = look
                    .bind(line.place.to_string())
                    .bind(line.class.as_str())
                    .bind(line.open)
                    .bind(after_at)
                    .bind(after_id);
            }
            for row in look.fetch_all(&mut *db).await? {
                let i = row.try_get::<i64, _>("line")?.stored::<usize>()?;
                let line = &query.lines[i];
                let cursor = FoundCursor::new(row.try_get("queued_at")?, row.try_get("id")?);
                let task = waiting_task_from(&row, line.place.clone(), line.class);
                rows[i].push((cursor, task));
            }
        }
        let entered: Vec<(String, String, i64)> = match query.latest_bound() {
            Some(bound) => {
                sqlx::query_as(ENTERED)
                    .bind(&pins)
                    .bind(&skip)
                    .bind(bound)
                    .bind(serde_json::to_string(&query.closed_places())?)
                    .fetch_all(&mut *db)
                    .await?
            }
            None => Vec::new(),
        };
        Ok(LineView::from_stored(
            query, now, rows, &entered, &self.unread,
        ))
    }

    async fn still_waiting(&self, tasks: &[(String, i64)]) -> Result<Vec<(String, i64)>> {
        let ids: Vec<&str> = tasks.iter().map(|(id, _)| id.as_str()).collect();
        let mut waiting: Vec<(String, i64)> = sqlx::query_as(STILL_WAITING)
            .bind(serde_json::to_string(&ids)?)
            .fetch_all(&self.pool)
            .await?;
        waiting.retain(|task| tasks.contains(task));
        Ok(waiting)
    }

    async fn take(
        &self, task: &WaitingTask, lease: &Lease<'_>, started: bool,
    ) -> Result<Option<Claim>> {
        self.take_if(TAKE, task, lease, started, Some(task.changes))
            .await
    }

    async fn take_to_end(
        &self, task: &WaitingTask, lease: &Lease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>> {
        self.take_if(TAKE_TO_END, task, lease, false, reason.unrunnable_at(task))
            .await
    }

    async fn renew(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewed>> {
        // One transaction, so a locked database is waited for once and not once
        // per claim. A statement that fails undoes only itself.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut renewed = Vec::with_capacity(held.len());
        for claim in held {
            let found: std::result::Result<Option<(bool, bool)>, _> = sqlx::query_as(RENEW)
                .bind(&claim.task_id)
                .bind(&claim.token)
                .bind(ttl.as_millis() as i64)
                .fetch_optional(&mut *tx)
                .await;
            renewed.push(match found {
                Ok(Some((cancelled, overdue))) => Renewed::Held { cancelled, overdue },
                Ok(None) => Renewed::Lost,
                Err(error) => {
                    tracing::warn!(task = %claim.task_id, %error, "renewing a claim failed");
                    Renewed::Unknown
                }
            });
        }
        tx.commit().await?;
        Ok(renewed)
    }

    async fn start(&self, id: &str, token: &str) -> Result<bool> {
        let started = sqlx::query(START)
            .bind(id)
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(started.rows_affected() > 0)
    }

    async fn free(&self, id: &str, token: &str, freed: &Freed) -> Result<FreeEnd> {
        let why = freed.why;
        // The first statement writes, so the transaction has the write lock
        // from there on, also when it changed nothing.
        let mut tx = self.pool.begin().await?;
        let written = sqlx::query(FREE)
            .bind(id)
            .bind(token)
            .bind(why.is_crash())
            .bind(why.is_lapse())
            .bind(why.is_hand_over())
            .bind(freed.place.to_string())
            .bind(freed.head_start_ms())
            .bind(SystemTime::now().unix_secs())
            .execute(&mut *tx)
            .await?;
        let end = if written.rows_affected() > 0 {
            FreeEnd::Freed
        } else {
            let word: Option<String> = sqlx::query_scalar(NOT_FREED)
                .bind(id)
                .bind(token)
                .bind(why.is_crash())
                .bind(why.is_lapse())
                .bind(why.is_hand_over())
                .fetch_optional(&mut *tx)
                .await?;
            word.map_or(Ok(FreeEnd::NotHeld), |word| FreeEnd::from_stored(&word))?
        };
        tx.commit().await?;
        Ok(end)
    }

    async fn move_claim(&self, id: &str, token: &str, lease: &Lease<'_>) -> Result<bool> {
        let moved = sqlx::query(MOVE_CLAIM)
            .bind(id)
            .bind(token)
            .bind(lease.token)
            .bind(lease.holder.to_string())
            .bind(lease.ttl_ms())
            .bind(SystemTime::now().unix_secs())
            .execute(&self.pool)
            .await?;
        Ok(moved.rows_affected() > 0)
    }

    async fn lapsed(&self, after: Option<&FoundCursor>, limit: usize) -> Result<Found<LapsedTask>> {
        let rows = self.page(LAPSED, None, after, limit, lapsed_from).await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn overdue(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<OverdueTask>> {
        let grace = Bind::Int(OverdueTask::HOLDER_GRACE.as_millis() as i64);
        let waiting = self
            .page(OVERDUE_WAITING, None, after, limit, waiting_from)
            .await?;
        let held = self
            .page(OVERDUE_HELD, Some(grace), after, limit, claim_from)
            .await?;
        let waiting = waiting
            .into_iter()
            .map(|(at, task)| (at, task.map(OverdueTask::Waiting)));
        let held = held
            .into_iter()
            .map(|(at, claim)| (at, claim.map(OverdueTask::Held)));
        Ok(Found::from_both(
            waiting.collect(),
            held.collect(),
            limit,
            &self.unread,
        ))
    }

    async fn cancelled_waiting(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>> {
        let rows = self
            .page(CANCELLED_WAITING, None, after, limit, waiting_from)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn waiting_kinds(&self) -> Result<Vec<WaitingKind>> {
        let rows: Vec<(String, Option<String>, String)> =
            sqlx::query_as(WAITING_KINDS).fetch_all(&self.pool).await?;
        Ok(WaitingKind::all_from_stored(rows))
    }

    async fn waiting_of(
        &self, revision: &str, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>> {
        let revision = Bind::Text(Some(revision.to_string()));
        let rows = self
            .page(WAITING_OF, Some(revision), after, limit, waiting_from)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn tied_to_gone(
        &self, alive: &[String], after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<TiedTask>> {
        let alive = Bind::Text(Some(serde_json::to_string(alive)?));
        let rows = self
            .page(TIED_TO_GONE, Some(alive), after, limit, tied_from)
            .await?;
        Ok(Found::from_stored(rows, limit, &self.unread))
    }

    async fn held_by_mains(&self) -> Result<Vec<HeldClaim>> {
        self.held_by_any(Holder::texts_of_mains()).await
    }

    async fn retie_all(&self, name: &str) -> Result<u64> {
        let tied = sqlx::query(RETIE_ALL)
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(tied.rows_affected())
    }

    async fn waiting_counts(&self, limit: u32) -> Result<Vec<WaitingCount>> {
        // One transaction, so a task that changes its line counts once.
        let mut tx = self.pool.begin().await?;
        let mut counts = Vec::new();
        let mut last = (String::new(), String::new());
        while let Some((line, count)) = Self::count_next_line(&mut tx, &last, limit).await? {
            counts.extend(count);
            last = line;
        }
        tx.commit().await?;
        Ok(counts)
    }

    async fn unfinished_of(&self, judge: &JudgeName, limit: u32) -> Result<u32> {
        sqlx::query_scalar::<_, i64>(UNFINISHED_OF)
            .bind(judge.as_str())
            .bind(WaitingCount::most(limit))
            .fetch_one(&self.pool)
            .await?
            .stored()
    }

    async fn waiting_of_judge(&self, judge: &JudgeName, limit: u32) -> Result<u32> {
        sqlx::query_scalar::<_, i64>(WAITING_OF_JUDGE)
            .bind(judge.as_str())
            .bind(WaitingCount::most(limit))
            .fetch_one(&self.pool)
            .await?
            .stored()
    }

    async fn held_by(&self, name: &str) -> Result<u32> {
        let holders = Holder::texts_of_helper(name);
        sqlx::query_scalar::<_, i64>(COUNT_HELD_BY)
            .bind(holders.start)
            .bind(holders.end)
            .fetch_one(&self.pool)
            .await?
            .stored()
    }

    async fn claims_of(&self, name: &str) -> Result<Vec<HeldClaim>> {
        self.held_by_any(Holder::texts_of_helper(name)).await
    }

    async fn position(&self, id: &str) -> Result<u32> {
        sqlx::query_scalar::<_, i64>(POSITION)
            .bind(id)
            .bind(WaitingTask::LAST_POSITION)
            .fetch_one(&self.pool)
            .await?
            .stored()
    }

    async fn uploads_of(&self, name: &str) -> Result<Vec<PathBuf>> {
        let inputs: Vec<(String, String)> = sqlx::query_as(UPLOADS_OF)
            .bind(name)
            .fetch_all(&self.pool)
            .await?;
        inputs
            .iter()
            .map(|(id, spec)| Input::stored_upload(id, spec))
            .collect()
    }

    async fn unfinished_uploads(&self) -> Result<Vec<PathBuf>> {
        let inputs: Vec<(String, String)> = sqlx::query_as(UNFINISHED_UPLOADS)
            .fetch_all(&self.pool)
            .await?;
        inputs
            .iter()
            .map(|(id, spec)| Input::stored_upload(id, spec))
            .collect()
    }
}

/// The row of a task that waits at `place`.
pub(super) fn waiting_task_from(
    row: &SqliteRow, place: Place, class: WorkClass,
) -> Result<WaitingTask> {
    Ok(WaitingTask {
        id: row.try_get("id")?,
        kind: row.try_get::<String, _>("kind")?.parse()?,
        judge: row
            .try_get::<Option<String>, _>("judge")?
            .map(JudgeName::try_from)
            .transpose()?,
        revision: row.try_get("revision")?,
        place,
        class,
        queued_at: row.try_get("queued_at")?,
        attempts: row.try_get::<i64, _>("attempts")?.stored()?,
        changes: row.try_get("changes")?,
    })
}
