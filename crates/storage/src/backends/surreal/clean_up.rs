//! What the clean-up finds in the line. The trait methods are in `line.rs`.

use std::ops::Range;

use surrealdb::types::{Datetime, SurrealValue, Value};

use super::SurrealStorage;
use super::dto::{FoundAtRow, FoundClaimRow};
use crate::dto::{Found, FoundCursor, HeldClaim};
use crate::error::{Result, StorageError};
use crate::ext::{SurrealDatetimeExt, decode};

/// The fields of a `FoundWaitingRow` beside `found_at`. A function that is given
/// a wrong type would fail the whole page.
macro_rules! waiting_fields {
    () => {
        "key AS task_id, kind, judge, revision, place ?? 'any' AS place,
         class ?? 'interactive' AS class,
         IF type::is_datetime(queued_at) { time::nano(queued_at) } AS queued_at, attempts,
         changes, pin"
    };
}
pub(super) use waiting_fields;

/// The fields of a `FoundClaimRow` beside `found_at`. An Apollo from before
/// helpers stores and claims tasks without some of them.
macro_rules! claim_fields {
    () => {
        "key AS task_id, kind, judge, revision, place ?? 'any' AS place, claim, claimed_by,
         attempts, started ?? false AS started, progressed ?? false AS progressed"
    };
}

/// A page of the tasks for which `$guard` holds, by the time `$key`, behind
/// `$after_at` and `$after_id`. A task without that time isn't found: `NONE` is
/// below every datetime.
macro_rules! page {
    ($fields:expr, $key:literal, $guard:literal) => {
        concat!(
            "SELECT time::nano(",
            $key,
            ") AS found_at, ",
            $fields,
            " FROM tasks WHERE ",
            $guard,
            " AND ",
            $key,
            " >= $after_at AND (",
            $key,
            " > $after_at OR key > $after_id)
             ORDER BY found_at, task_id LIMIT $limit"
        )
    };
}

pub(super) const LAPSED: &str = page!(
    claim_fields!(),
    "lease_until",
    "state = 'processing' AND claim != NONE AND lease_until < time::now()"
);

pub(super) const OVERDUE_WAITING: &str = page!(
    waiting_fields!(),
    "deadline_at",
    "state = 'queued' AND queued_at != NONE AND deadline_at <= time::now()"
);

/// `$given` is how long a holder has after the end time.
pub(super) const OVERDUE_HELD: &str = page!(
    claim_fields!(),
    "deadline_at",
    "state = 'processing' AND claim != NONE AND deadline_at < time::now() - $given"
);

pub(super) const CANCELLED_WAITING: &str = page!(
    waiting_fields!(),
    "queued_at",
    "state = 'queued' AND cancel_requested = true"
);

pub(super) const WAITING_OF: &str = page!(
    waiting_fields!(),
    "queued_at",
    "state = 'queued' AND revision = $given"
);

/// `$given` is the names of the mains that are there. `pin >= ''` is every tie,
/// in a form the index is used for.
pub(super) const TIED_TO_GONE: &str = page!(
    waiting_fields!(),
    "queued_at",
    "state = 'queued' AND pin >= '' AND pin NOT IN $given"
);

pub(super) const WAITING_KINDS: &str =
    "SELECT kind, judge, revision FROM tasks WHERE state = 'queued'
     GROUP BY kind, judge, revision";

/// A held task whose holder is one of `Holder::texts_of_mains` or
/// `Holder::texts_of_helper`, from `$from` to before `$to`.
macro_rules! held_by {
    () => {
        "state = 'processing' AND claim != NONE AND claimed_by >= $from AND claimed_by < $to"
    };
}
pub(super) use held_by;

pub(super) const HELD_BY: &str = concat!(
    "SELECT 0 AS found_at, ",
    claim_fields!(),
    " FROM tasks WHERE ",
    held_by!(),
    " ORDER BY task_id"
);

/// One block, so no task ends between the reads and the write. Each state is
/// asked on its own, or the index of the ties isn't used.
pub(super) const RETIE_ALL: &str = "{
    LET $waiting = (SELECT VALUE id FROM tasks
        WHERE state = 'queued' AND pin >= '' AND pin != $name);
    LET $held = (SELECT VALUE id FROM tasks
        WHERE state = 'processing' AND pin >= '' AND pin != $name);
    UPDATE array::concat($waiting, $held) SET pin = $name RETURN NONE;
    RETURN array::len($waiting) + array::len($held);
}";

impl SurrealStorage {
    /// Runs `sql`, one of the pages, with `given` as its `$given`. Gives the
    /// position of each row, and what its `R` becomes.
    pub(super) async fn page<R, T>(
        &self, sql: &'static str, given: impl SurrealValue + 'static, after: Option<&FoundCursor>,
        limit: usize,
    ) -> Result<Vec<(FoundCursor, Result<T>)>>
    where
        R: SurrealValue,
        T: TryFrom<R, Error = StorageError>,
    {
        let (after_at, after_id, limit) = FoundCursor::binds(after, limit);
        let rows: Vec<Value> = self
            .db
            .query(sql)
            .bind(("given", given))
            .bind(("after_at", Datetime::from_nanos(after_at)))
            .bind(("after_id", after_id.to_string()))
            .bind(("limit", limit))
            .await?
            .take(0)?;
        Self::each_found::<R, T>(rows)
    }

    /// The claims whose holder is one of `holders`, by task id.
    pub(super) async fn held_by_any(&self, holders: Range<String>) -> Result<Vec<HeldClaim>> {
        let rows: Vec<Value> = self
            .db
            .query(HELD_BY)
            .bind(("from", holders.start))
            .bind(("to", holders.end))
            .await?
            .take(0)?;
        let rows = Self::each_found::<FoundClaimRow, _>(rows)?;
        Ok(Found::readable(rows, &self.unread))
    }

    /// Reads each row on its own: as one list, a row that can't be read would
    /// hide all others.
    fn each_found<R, T>(rows: Vec<Value>) -> Result<Vec<(FoundCursor, Result<T>)>>
    where
        R: SurrealValue,
        T: TryFrom<R, Error = StorageError>,
    {
        rows.into_iter()
            .map(|row| {
                let cursor = decode::<FoundAtRow>(row.clone())?.into();
                let task = decode::<R>(row).and_then(T::try_from);
                Ok((cursor, task))
            })
            .collect()
    }
}
