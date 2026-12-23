//! What the new path admits: an interactive Classify takes one place under
//! `[app].max_pending` and one under each of its plan's models' own
//! `max_pending`; a bulk one takes one place under a limit of its own, and a
//! judge's task one under its judge's `max_queued`, and none under those. A
//! place is held until its task finishes.
//!
//! - `admission`   — [`Admission`]: the counters, the limit checks, and the
//!   reservations held for stored tasks
//! - `reservation` — [`Reservation`]: one task's share of the counters,
//!   given back on drop, and [`RunningMark`]: a judge's task that is being
//!   judged

mod admission;
mod reservation;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use admission::JudgePlaces;
pub(crate) use admission::{Admission, Taken};
pub(crate) use reservation::{Reservation, RunningMark};
