use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;

use crate::error::Result;
use crate::ext::StoredIntExt;

/// How much waits in one line: at a place, in a class.
///
/// Classify and judge tasks each count up to the limit asked for and one more,
/// so many of one sort don't hide those of the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingCount {
    pub place: Place,
    pub class: WorkClass,
    /// Every task, those of judges too.
    pub tasks: u32,
    /// The part of `tasks` that are judge tasks.
    pub judge_tasks: u32,
    /// How long ago the task at the head of the line was accepted, on the
    /// database's clock.
    pub oldest_age: Duration,
}

impl WaitingCount {
    /// How many tasks of a sort to count at most, to tell whether there are
    /// more than `limit`. SurrealDB refuses a `LIMIT` above `u32::MAX`.
    pub(crate) fn most(limit: u32) -> i64 {
        limit.saturating_add(1).into()
    }

    /// From the stored place and class, the numbers, and the age in
    /// milliseconds. `None` when nothing waits there, and for a line whose name
    /// can't be read, which is logged.
    pub(crate) fn from_stored(
        (place, class): &(String, String), tasks: i64, judge_tasks: i64, oldest_age_ms: i64,
    ) -> Result<Option<Self>> {
        if tasks == 0 {
            return Ok(None);
        }
        let (at, of) = match (place.parse(), class.parse()) {
            (Ok(at), Ok(of)) => (at, of),
            _ => {
                tracing::warn!(%place, %class, tasks, "tasks wait in a line that can't be read");
                return Ok(None);
            }
        };
        Ok(Some(Self {
            place: at,
            class: of,
            tasks: tasks.stored()?,
            judge_tasks: judge_tasks.stored()?,
            // A clock that was set back gives a negative age.
            oldest_age: Duration::from_millis(oldest_age_ms.max(0).unsigned_abs()),
        }))
    }
}
