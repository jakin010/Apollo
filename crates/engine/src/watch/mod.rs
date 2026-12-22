//! Task change notifications, for `Tasks.Watch` and `Classify`'s
//! `wait_seconds`.
//!
//! The engine's store is wrapped in [`Bumping`], which sends a `WatchBump`
//! after each write that changed a task. Every write goes through the store,
//! so nothing that changes a task can forget to announce it. A
//! `ProgressWatch` follows one task's progress on them.

mod bumping;
pub mod progress_watch;

#[cfg(test)]
mod tests;

pub(crate) use bumping::{BUMP_BUFFER, Bumping};
