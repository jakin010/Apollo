//! What the clean-up finds in the line. The trait methods are in `line.rs`.

use std::ops::Range;

use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::subject::JudgeName;

use super::SqliteStorage;
use super::bind::Bind;
use super::clock::now_ms;
use super::line::waiting_task_from;
use crate::dto::{Found, FoundCursor, HeldClaim, LapsedTask, TiedTask, WaitingTask};
use crate::error::Result;
use crate::ext::StoredIntExt;

/// The columns of [`waiting_from`] and [`tied_from`] beside `found_at`.
macro_rules! waiting_columns {
    () => {
        "id, kind, judge, revision, place, class, queued_at, attempts, changes, pin"
    };
}
pub(super) use waiting_columns;

/// The columns of [`claim_from`] and [`lapsed_from`] beside `found_at`.
macro_rules! claim_columns {
    () => {
        "id, kind, judge, revision, place, claim, claimed_by, attempts, started,
         progressed"
    };
}

/// A page of the tasks for which `$guard` holds, by the time `$key`. Binds: the
/// time and id it starts behind, the limit, and what `$guard` has as ?4.
macro_rules! page {
    ($columns:expr, $key:literal, $($guard:expr),+) => {
        concat!(
            "SELECT ", $key, " AS found_at, ", $columns, " FROM tasks WHERE ", $($guard),+,
            " AND (", $key, ", id) > (?1, ?2) ORDER BY ", $key, ", id LIMIT ?3"
        )
    };
}

pub(super) const LAPSED: &str = page!(
    claim_columns!(),
    "lease_until",
    "state = 'processing' AND claim IS NOT NULL AND lease_until < ",
    now_ms!()
);

pub(super) const OVERDUE_WAITING: &str = page!(
    waiting_columns!(),
    "deadline_at",
    "state = 'queued' AND queued_at IS NOT NULL AND deadline_at <= ",
    now_ms!()
);

/// ?4 is how long a holder has after the end time.
pub(super) const OVERDUE_HELD: &str = page!(
    claim_columns!(),
    "deadline_at",
    "state = 'processing' AND claim IS NOT NULL AND deadline_at < ",
    now_ms!(),
    " - ?4"
);

pub(super) const CANCELLED_WAITING: &str = page!(
    waiting_columns!(),
    "queued_at",
    "state = 'queued' AND cancel_requested = 1"
);

pub(super) const WAITING_OF: &str = page!(
    waiting_columns!(),
    "queued_at",
    "state = 'queued' AND revision = ?4"
);

/// ?4 is the names of the mains that are there, as JSON.
pub(super) const TIED_TO_GONE: &str = page!(
    waiting_columns!(),
    "queued_at",
    "state = 'queued' AND pin IS NOT NULL AND pin NOT IN (SELECT value FROM json_each(?4))"
);

pub(super) const WAITING_KINDS: &str =
    "SELECT DISTINCT kind, judge, revision FROM tasks WHERE state = 'queued'";

/// A held task whose holder is one of `Holder::texts_of_mains` or
/// `Holder::texts_of_helper`, from ?1 to before ?2.
macro_rules! held_by {
    () => {
        "state = 'processing' AND claim IS NOT NULL AND claimed_by >= ?1 AND claimed_by < ?2"
    };
}
pub(super) use held_by;

pub(super) const HELD_BY: &str = concat!(
    "SELECT ",
    claim_columns!(),
    " FROM tasks WHERE ",
    held_by!(),
    " ORDER BY id"
);

pub(super) const RETIE_ALL: &str = "UPDATE tasks SET pin = ?1
    WHERE state IN ('queued', 'processing') AND pin IS NOT NULL AND pin <> ?1";

impl SqliteStorage {
    /// Runs `sql`, one of the pages, with `given` as its ?4. Gives the position
    /// of each row, and what `read` makes of it.
    pub(super) async fn page<T>(
        &self, sql: &'static str, given: Option<Bind>, after: Option<&FoundCursor>, limit: usize,
        read: fn(&SqliteRow) -> Result<T>,
    ) -> Result<Vec<(FoundCursor, Result<T>)>> {
        let (at, id, limit) = FoundCursor::binds(after, limit);
        let page = sqlx::query(sql).bind(at).bind(id).bind(limit);
        let page = match given {
            Some(Bind::Text(text)) => page.bind(text),
            Some(Bind::Int(number)) => page.bind(number),
            None => page,
        };
        let rows = page.fetch_all(&self.pool).await?;
        rows.iter()
            .map(|row| {
                let cursor = FoundCursor::new(row.try_get("found_at")?, row.try_get("id")?);
                Ok((cursor, read(row)))
            })
            .collect()
    }

    /// The claims whose holder is one of `holders`, by task id.
    pub(super) async fn held_by_any(&self, holders: Range<String>) -> Result<Vec<HeldClaim>> {
        let rows = sqlx::query(HELD_BY)
            .bind(holders.start)
            .bind(holders.end)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| Ok((FoundCursor::new(0, row.try_get("id")?), claim_from(row))))
            .collect::<Result<_>>()
            .map(|rows| Found::readable(rows, &self.unread))
    }
}

pub(super) fn waiting_from(row: &SqliteRow) -> Result<WaitingTask> {
    let place = row.try_get::<String, _>("place")?.parse()?;
    let class = row.try_get::<String, _>("class")?.parse()?;
    waiting_task_from(row, place, class)
}

pub(super) fn tied_from(row: &SqliteRow) -> Result<TiedTask> {
    Ok(TiedTask {
        task: waiting_from(row)?,
        pin: row.try_get("pin")?,
    })
}

pub(super) fn claim_from(row: &SqliteRow) -> Result<HeldClaim> {
    let holder: Option<String> = row.try_get("claimed_by")?;
    Ok(HeldClaim {
        task_id: row.try_get("id")?,
        token: row.try_get("claim")?,
        // A claim must be freed whoever held it.
        holder: holder.and_then(|holder| holder.parse().ok()),
        place: row.try_get::<String, _>("place")?.parse()?,
        attempts: row.try_get::<i64, _>("attempts")?.stored()?,
        started: row.try_get("started")?,
        progressed: row.try_get("progressed")?,
    })
}

pub(super) fn lapsed_from(row: &SqliteRow) -> Result<LapsedTask> {
    Ok(LapsedTask {
        claim: claim_from(row)?,
        kind: row.try_get::<String, _>("kind")?.parse()?,
        judge: row
            .try_get::<Option<String>, _>("judge")?
            .map(JudgeName::try_from)
            .transpose()?,
        revision: row.try_get("revision")?,
    })
}
