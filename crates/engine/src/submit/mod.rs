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
//! - `resolve`             — [`Submit::resolve`]: a subject's sources to the
//!   copies stored with its judge task
//! - `runs_submitted`      — [`RunsSubmitted`]: what runs the tasks a
//!   submission stored
//! - `source_results`      — [`SourceResults`](source_results::SourceResults):
//!   the state of each result a policy needs of a source, and the copy
//! - `unread_parts`        — [`UnreadParts`](unread_parts::UnreadParts): the
//!   message that refuses a subject with results that can't be used

mod classified;
mod classify;
mod classify_submission;
mod resolve;
mod runs_submitted;
mod source_results;
mod submit;
mod unread_parts;

#[cfg(test)]
mod tests;

pub(crate) use classified::{Claim, Classified};
pub use classify_submission::{ClassifySubmission, Content};
pub(crate) use runs_submitted::RunsSubmitted;
pub(crate) use submit::Submit;
