//! Taking a request in: its plan resolved and stored as a revision, its
//! idempotency key checked, and its task stored with its input.
//!
//! - `submit`              — [`Submit`]: the store, upload folder and node a
//!   submission goes to
//! - `classify`            — [`Submit::classify`]: a Classify request to a
//!   stored task
//! - `classified`          — [`Classified`]: the task a Classify gave, and
//!   the claim this node took on it
//! - `classify_submission` — [`ClassifySubmission`]: what a Classify asks
//!   for, and its `request_hash`
//! - `runs_submitted`      — [`RunsSubmitted`]: what runs the tasks a
//!   submission stored

mod classified;
mod classify;
mod classify_submission;
mod runs_submitted;
mod submit;

#[cfg(test)]
mod tests;

pub(crate) use classified::{Claim, Classified};
pub(crate) use classify_submission::{ClassifySubmission, Content};
pub(crate) use runs_submitted::RunsSubmitted;
pub(crate) use submit::Submit;
