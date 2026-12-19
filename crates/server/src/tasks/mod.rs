//! The `Tasks` service on the new engine handle.
//!
//! - `tasks_service` — [`TasksService`]: the seven RPCs
//! - `classify`      — taking a Classify or ClassifyStream in: the profile
//!   the caller may run, the content staged, the task answered
//! - `idle`          — [`Idle`]: how long an upload has gone without content
//! - `read`          — what Get, Watch, List, Cancel and Delete read: a task
//!   its caller may see, a watch's events, a page of tasks
//! - `staged_upload` — [`StagedUpload`]: the legacy `Inference` service's
//!   upload file, removed unless a task takes it

mod classify;
mod idle;
mod read;
mod staged_upload;
mod tasks_service;

#[cfg(test)]
mod tests;

pub(crate) use idle::Idle;
pub(crate) use staged_upload::StagedUpload;
pub use tasks_service::{TasksService, tasks_service};
