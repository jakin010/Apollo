//! The `Tasks` service on the new engine handle.
//!
//! - `tasks_service` — [`TasksService`]: the seven RPCs, and the reads they
//!   share
//! - `classify`      — taking a Classify or ClassifyStream in: the profile
//!   the caller may run, the content staged, the task answered
//! - `idle`          — [`Idle`]: how long an upload has gone without content
//! - `staged_upload` — [`StagedUpload`]: the legacy `Inference` service's
//!   upload file, removed unless a task takes it

mod classify;
mod idle;
mod staged_upload;
mod tasks_service;

#[cfg(test)]
mod tests;

pub(crate) use idle::Idle;
pub(crate) use staged_upload::StagedUpload;
pub use tasks_service::{TasksService, tasks_service};
