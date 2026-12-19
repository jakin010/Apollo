//! Task change notifications, for `WatchTask` and `Classify`'s `wait_seconds`.
//!
//! The engine's storage is wrapped in [`Notifying`], which announces the id of
//! every task a write changed on a broadcast channel. Every lifecycle write goes
//! through storage, so nothing that changes a task can forget to announce it.
//! A [`TaskWatch`] follows one task: the task now, then again after each change,
//! until it finishes.

mod notifying;
// The new engine's watch; until the engine handle serves it, only its tests do.
#[cfg_attr(not(test), expect(dead_code))]
pub(crate) mod progress_watch;
mod task_watch;

#[cfg(test)]
mod tests;

pub(crate) use notifying::{CHANGE_BUFFER, Notifying};
pub use task_watch::TaskWatch;
