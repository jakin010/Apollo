//! What the new path admits: an interactive Classify takes one place under
//! `[app].max_pending` and one under each of its plan's models' own
//! `max_pending`; a bulk one takes one place under a limit of its own, and a
//! judge's task one under its judge's `max_queued`, and none under those. A
//! place is held until its task finishes.
//!
//! - `admission`   — [`Admission`]: the counters, the limit checks, and the
//!   reservations held for stored tasks
//! - `reservation` — [`Reservation`]: one task's share of the counters,
//!   given back on drop

mod admission;
mod reservation;

#[cfg(test)]
mod tests;

pub(crate) use admission::Admission;
pub(crate) use reservation::Reservation;
