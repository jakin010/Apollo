//! Task change notifications, for `WatchTask` and `Classify`'s `wait_seconds`.
//!
//! The engine's storage is wrapped in [`Notifying`], which announces the id of
//! every task a write changed on a broadcast channel. Every lifecycle write goes
//! through storage, so nothing that changes a task can forget to announce it.
//! A [`TaskWatch`] follows one task: the task now, then again after each change,
//! until it finishes.

mod notifying;
mod task_watch;

pub(crate) use notifying::{CHANGE_BUFFER, Notifying};
pub use task_watch::TaskWatch;
