//! What a main accepts, and what it runs.
//!
//! - `line_counts` — [`LineCounts`]: the limits for new work, counted over all
//!   mains in the database: `[app].max_pending` and `max_pending_bulk` for the
//!   waiting Classify tasks, and each judge's `max_queued`
//! - `admission`   — [`Admission`]: the tasks this main runs, for its status and
//!   load, and the memory limit
//! - `reservation` — [`Reservation`]: one running task's share of those counts,
//!   given back on drop, and [`RunningMark`]: a judge's task that is being
//!   judged

mod admission;
mod line_counts;
mod reservation;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use admission::JudgePlaces;
pub(crate) use admission::{Admission, Taken};
pub(crate) use line_counts::{Accepted, LineCounts, LineNumbers, NewWork};
use reservation::Reservation;
pub(crate) use reservation::RunningMark;
