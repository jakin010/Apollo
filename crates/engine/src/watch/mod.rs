//! Task change notifications, for `WatchTask` and `Classify`'s `wait_seconds`.
//!
//! The engine's storage is wrapped in [`Notifying`], which announces the id of
//! every task a write changed on a broadcast channel. Every lifecycle write goes
//! through storage, so nothing that changes a task can forget to announce it.
//! A [`TaskWatch`] follows one task: the task now, then again after each change,
//! until it finishes.
//!
//! The new engine's store is wrapped in [`Bumping`], which sends a
//! `WatchBump` after each write that changed a task; a `ProgressWatch`
//! follows one task's progress on them.

mod bumping;
mod notifying;
pub(crate) mod progress_watch;
mod task_watch;

#[cfg(test)]
mod tests;

pub(crate) use bumping::{BUMP_BUFFER, Bumping};
pub(crate) use notifying::{CHANGE_BUFFER, Notifying};
pub use task_watch::TaskWatch;
