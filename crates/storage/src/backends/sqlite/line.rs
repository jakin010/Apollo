use std::time::SystemTime;

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::SystemTimeExt;
use apollo_domain::subject::JudgeName;

use super::SqliteStorage;
use super::clock::now_ms;
use crate::TaskLease;
use crate::dto::{Claim, EndReason, LineQuery, LineView, QueriedLine, WaitingTask};
use crate::error::Result;
use crate::ext::StoredIntExt;
use crate::store::LineStore;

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
        &self, sql: &'static str, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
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
    async fn waiting(&self, query: &LineQuery) -> Result<LineView> {
        let mut db = self.pool.acquire().await?;
        let now: i64 = sqlx::query_scalar(concat!("SELECT ", now_ms!()))
            .fetch_one(&mut *db)
            .await?;
        let pins = serde_json::to_string(&query.pins)?;
        let skip = serde_json::to_string(&query.skip)?;
        let mut tasks = Vec::new();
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
                tasks.push(waiting_task_from(&row, &query.lines)?);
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
        Ok(LineView::from_stored(query, now, tasks, &entered))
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
        &self, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
    ) -> Result<Option<Claim>> {
        self.take_if(TAKE, task, lease, started, Some(task.changes))
            .await
    }

    async fn take_to_end(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>> {
        self.take_if(TAKE_TO_END, task, lease, false, reason.unrunnable_at(task))
            .await
    }
}

/// A row of [`look_sql`], whose `line` is an index into `lines`.
fn waiting_task_from(row: &SqliteRow, lines: &[QueriedLine]) -> Result<WaitingTask> {
    let line = &lines[row.try_get::<i64, _>("line")?.stored::<usize>()?];
    Ok(WaitingTask {
        id: row.try_get("id")?,
        kind: row.try_get::<String, _>("kind")?.parse()?,
        judge: row
            .try_get::<Option<String>, _>("judge")?
            .map(JudgeName::try_from)
            .transpose()?,
        revision: row.try_get("revision")?,
        place: line.place.clone(),
        class: line.class,
        queued_at: row.try_get("queued_at")?,
        attempts: row.try_get::<i64, _>("attempts")?.stored()?,
        changes: row.try_get("changes")?,
    })
}
