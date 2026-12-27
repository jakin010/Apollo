//! How much waits and is held, and what a main still needs. The trait methods
//! are in `line.rs`.

use sqlx::SqliteConnection;

use super::SqliteStorage;
use super::clean_up::held_by;
use super::clock::now_ms;
use crate::dto::WaitingCount;
use crate::error::Result;

/// The first line behind that of the place ?1 and the class ?2. Two searches:
/// `(place, class) > (?1, ?2)` reads the whole rest of the place's tasks.
pub(super) const NEXT_LINE: &str = "
    SELECT place, class FROM tasks INDEXED BY idx_tasks_line
    WHERE state = 'queued' AND place = ?1 AND class > ?2
    UNION ALL
    SELECT place, class FROM tasks INDEXED BY idx_tasks_line
    WHERE state = 'queued' AND place > ?1
    ORDER BY place, class LIMIT 1";

/// The tasks of the line of ?1 and ?2.
macro_rules! line {
    () => {
        "tasks INDEXED BY idx_tasks_line
         WHERE state = 'queued' AND place = ?1 AND class = ?2 AND queued_at IS NOT NULL"
    };
}

/// All tasks of the line of ?1 and ?2, the judge tasks among them, and the age
/// of the oldest. Reads the first ?3. Only when those are all there may be and
/// hold judge tasks, it counts the others again, up to ?3: more may stand
/// behind.
pub(super) const COUNT_LINE: &str = concat!(
    "WITH first AS (SELECT kind, queued_at FROM ",
    line!(),
    " ORDER BY queued_at, id LIMIT ?3),
     counted AS (SELECT COUNT(*) AS number, COUNT(*) FILTER (WHERE kind = 'judge') AS judged,
                        MIN(queued_at) AS oldest FROM first)
     SELECT CASE WHEN judged > 0 AND number = ?3
                 THEN judged + (SELECT COUNT(*) FROM (SELECT 1 FROM ",
    line!(),
    " AND kind <> 'judge' LIMIT ?3))
                 ELSE number END,
            judged, COALESCE(",
    now_ms!(),
    " - oldest, 0)
     FROM counted"
);

pub(super) const UNFINISHED_OF: &str = "SELECT COUNT(*) FROM (
    SELECT 1 FROM tasks WHERE judge = ?1 AND state IN ('queued', 'processing') LIMIT ?2)";

pub(super) const WAITING_OF_JUDGE: &str = "SELECT COUNT(*) FROM (
    SELECT 1 FROM tasks WHERE judge = ?1 AND state = 'queued' LIMIT ?2)";

pub(super) const COUNT_HELD_BY: &str = concat!("SELECT COUNT(*) FROM tasks WHERE ", held_by!());

/// The tasks in front of ?1 in its line, up to ?2.
pub(super) const POSITION: &str = "SELECT COUNT(*) FROM (
    SELECT 1 FROM tasks AS own CROSS JOIN tasks AS ahead INDEXED BY idx_tasks_line
    WHERE own.id = ?1 AND own.state = 'queued'
        AND ahead.state = 'queued' AND ahead.place = own.place AND ahead.class = own.class
        AND (ahead.queued_at, ahead.id) < (own.queued_at, own.id)
    LIMIT ?2)";

/// The inputs of the unfinished tasks tied to ?1 that are uploads.
pub(super) const UPLOADS_OF: &str =
    "SELECT id, spec_json FROM tasks JOIN task_inputs ON task_id = id
    WHERE state IN ('queued', 'processing') AND pin = ?1 AND spec_json GLOB '{\"Bytes\":*'";

/// [`UPLOADS_OF`] of every task, tied or not.
pub(super) const UNFINISHED_UPLOADS: &str =
    "SELECT id, spec_json FROM tasks JOIN task_inputs ON task_id = id
    WHERE state IN ('queued', 'processing') AND spec_json GLOB '{\"Bytes\":*'";

impl SqliteStorage {
    /// What waits in the first line behind `last`, and that line's stored place
    /// and class. `None` when `last` was the last one.
    pub(super) async fn count_next_line(
        db: &mut SqliteConnection, last: &(String, String), limit: u32,
    ) -> Result<Option<((String, String), Option<WaitingCount>)>> {
        let next: Option<(String, String)> = sqlx::query_as(NEXT_LINE)
            .bind(&last.0)
            .bind(&last.1)
            .fetch_optional(&mut *db)
            .await?;
        let Some(line) = next else {
            return Ok(None);
        };
        let (tasks, judge_tasks, oldest_age_ms) = sqlx::query_as(COUNT_LINE)
            .bind(&line.0)
            .bind(&line.1)
            .bind(WaitingCount::most(limit))
            .fetch_one(db)
            .await?;
        let count = WaitingCount::from_stored(&line, tasks, judge_tasks, oldest_age_ms)?;
        Ok(Some((line, count)))
    }
}
