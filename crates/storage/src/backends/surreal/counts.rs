//! How much waits and is held, and what a main still needs. The trait methods
//! are in `line.rs`.
//!
//! Each constant is one block or one transaction, so its reads see one moment.
//! Where a read looks for what an earlier one found, it has to be a transaction:
//! inside a block the planner doesn't know the value of a `LET`, and the read
//! goes over every waiting task. The value of a transaction is that of its
//! `RETURN`, the statement before the `COMMIT`.

use surrealdb::engine::any::Any;
use surrealdb::method::Query;

use super::SurrealStorage;
use super::clean_up::held_by;
use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;

/// The tasks of the line `$place` and `$class`. A task without a position isn't
/// in the line, and `NONE` is below every datetime.
macro_rules! line {
    () => {
        "tasks WHERE state = 'queued' AND place = $place AND class = $class
             AND queued_at >= d'1970-01-01T00:00:00Z'"
    };
}

/// Counts the first line behind that of `$last_place` and `$last_class`, as a
/// `WaitingCountRow`; `NONE` when there is none. An empty text comes before
/// every place.
///
/// Reads the first `$most` tasks. Only when those are all there may be and hold
/// judge tasks, it counts the others again, up to `$most`: more may stand
/// behind.
pub(super) const COUNT_NEXT_LINE: &str = concat!(
    "BEGIN TRANSACTION;
    LET $next = (SELECT place, class FROM tasks
            WHERE state = 'queued' AND place = $last_place AND class > $last_class
                AND type::is_string(class)
            ORDER BY class LIMIT 1)[0]
        ?? (SELECT place, class FROM tasks
            WHERE state = 'queued' AND place > $last_place
                AND type::is_string(place) AND type::is_string(class)
            ORDER BY place, class LIMIT 1)[0];
    LET $place = $next.place;
    LET $class = $next.class;
    LET $first = (SELECT queued_at, kind = 'judge' AS judged FROM ",
    line!(),
    " ORDER BY queued_at LIMIT $most);
    LET $judged = array::len($first.filter(|$task| $task.judged));
    LET $others = IF $judged > 0 AND array::len($first) >= $most {
        array::len((SELECT VALUE key FROM ",
    line!(),
    " AND kind != 'judge' LIMIT $most))
    } ELSE { array::len($first) - $judged };
    LET $now = time::now();
    RETURN IF $next = NONE { NONE } ELSE { {
        place: $place, class: $class, tasks: $judged + $others, judge_tasks: $judged,
        oldest_age_ms: time::millis($now) - time::millis($first[0].queued_at ?? $now)
    } };
    COMMIT TRANSACTION;"
);

/// Each state is asked on its own: with both in one condition every finished
/// task of the judge is read too.
pub(super) const UNFINISHED_OF: &str = "{
    LET $waiting = (SELECT VALUE key FROM tasks
        WHERE judge = $judge AND state = 'queued' LIMIT $most);
    LET $held = (SELECT VALUE key FROM tasks
        WHERE judge = $judge AND state = 'processing' LIMIT $most);
    RETURN math::min([array::len($waiting) + array::len($held), $most]);
}";

pub(super) const WAITING_OF_JUDGE: &str = "RETURN array::len(
    (SELECT VALUE key FROM tasks WHERE judge = $judge AND state = 'queued' LIMIT $most))";

pub(super) const COUNT_HELD_BY: &str = concat!(
    "RETURN array::len((SELECT VALUE key FROM tasks WHERE ",
    held_by!(),
    "))"
);

/// The tasks in front of `$id` in its line, up to `$most`. For a task that
/// doesn't wait the values are `NONE`, and nothing has those.
pub(super) const POSITION: &str = concat!(
    "BEGIN TRANSACTION;
    LET $own = (SELECT place, class, queued_at FROM ONLY type::record('tasks', $id)
        WHERE state = 'queued');
    LET $place = $own.place;
    LET $class = $own.class;
    LET $at = $own.queued_at;
    RETURN array::len((SELECT VALUE key FROM ",
    line!(),
    " AND queued_at <= $at AND (queued_at < $at OR key < $id) LIMIT $most));
    COMMIT TRANSACTION;"
);

/// The inputs of the unfinished tasks for which `$which` holds too that are
/// uploads. Each state is asked on its own, or the index of the ties isn't used.
macro_rules! uploads {
    ($which:literal) => {
        concat!(
            "{
    LET $waiting = (SELECT VALUE key FROM tasks WHERE state = 'queued'",
            $which,
            ");
    LET $held = (SELECT VALUE key FROM tasks WHERE state = 'processing'",
            $which,
            ");
    LET $inputs = array::concat($waiting, $held).map(|$key| type::record('task_inputs', $key));
    RETURN (SELECT task_id, spec_json FROM $inputs
        WHERE string::starts_with(spec_json, '{\"Bytes\":'));
}"
        )
    };
}

pub(super) const UPLOADS_OF: &str = uploads!(" AND pin = $name");

/// [`UPLOADS_OF`] of every task, tied or not.
pub(super) const UNFINISHED_UPLOADS: &str = uploads!("");

impl SurrealStorage {
    /// The number that `query`, one of the counts, gives: a block is its only
    /// statement, a transaction ends with its value and the `COMMIT`.
    pub(super) async fn number(query: Query<'_, Any>) -> Result<u32> {
        let mut response = query.await?.check()?;
        let last = response.num_statements().saturating_sub(2);
        let number: Option<i64> = response.take(last)?;
        number
            .ok_or_else(|| StorageError::Surreal("a count of tasks gave no number".into()))?
            .stored()
    }
}
