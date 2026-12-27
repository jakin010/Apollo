//! How an asker takes work from the line in the database: a main for itself.
//! It looks for the oldest task it can run, without reading thousands it can't
//! again each time.
//!
//! - `line`     — [`Line`]: a main's loop, which takes a task for each free slot
//! - `walk`     — `Walk`: one search through the places of the line, in order
//! - `waker`    — [`LineWaker`]: tells the loop that there may be more to take
//! - `asker`    — [`Asker`]: what an asker keeps between two walks
//! - `bounds`   — [`Bounds`]: where the next look at each place starts
//! - `needs`    — [`Needs`]: which models the tasks it read need next
//! - `failures` — `Failures`: logs a failure that repeats once

mod asker;
mod bounds;
mod failures;
mod line;
mod needs;
mod waker;
mod walk;

pub(crate) use asker::Asker;
pub(crate) use bounds::BoundDrops;
pub(crate) use line::{CanRun, Line, LineRuns, PreferredPlace, Taken};
pub(crate) use needs::Needs;
pub(crate) use waker::LineWaker;
