//! The `Tasks` service on the new engine handle.
//!
//! - `tasks_service` — [`TasksService`]: the eight RPCs
//! - `classify`      — taking a Classify or ClassifyStream in: the profile
//!   the caller may run, the content staged, the task answered
//! - `judge`         — taking a Judge in: its shape checked, the task answered
//! - `idle`          — [`Idle`]: how long an upload has gone without content
//! - `read`          — what Get, Watch, List, Cancel and Delete read: a task
//!   its caller may see, a watch's events, a page of tasks

mod classify;
mod idle;
mod judge;
mod read;
mod tasks_service;

#[cfg(test)]
mod tests;

pub(crate) use idle::Idle;
pub use tasks_service::{TasksService, tasks_service};
