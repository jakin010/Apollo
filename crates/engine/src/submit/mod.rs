//! Taking a request in: its idempotency key checked, its plan or policy stored
//! as a revision, and its task stored with its input.
//!
//! - `submit`              — [`Submit`]: the store, upload folder and node a
//!   submission goes to
//! - `classify`            — [`Submit::classify`]: a Classify request to a
//!   stored task
//! - `judge`               — [`Submit::judge`]: a Judge request to a stored
//!   task
//! - `persist`             — [`Submit::persist`]: the store of a new task of
//!   either kind
//! - `repeat`              — [`Submit::repeat_of`]: the task a `request_id`
//!   gave before
//! - `classified`          — [`Classified`]: the task a submission gave, and
//!   the claim of one that started at once
//! - `classify_submission` — [`ClassifySubmission`]: what a Classify asks
//!   for, and its `request_hash`
//! - `judge_submission`    — [`JudgeSubmission`]: what a Judge asks for, and
//!   its `request_hash`
//! - `subject_key`         — [`SubjectKey`]: the caller's key of a subject
//! - `canonical`           — [`Canonical`](canonical::Canonical): the encoding
//!   a `request_hash` is made of
//! - `resolve`             — [`Submit::resolve`]: a subject's sources to the
//!   copies stored with its judge task
//! - `runs_submitted`      — [`RunsSubmitted`]: which new tasks start at
//!   once, and what runs them
//! - `source_results`      — [`SourceResults`](source_results::SourceResults):
//!   the state of each result a policy needs of a source, and the copy
//! - `unread_parts`        — [`UnreadParts`]: the message that refuses a subject
//!   with results that can't be used, also at its run

mod canonical;
mod classified;
mod classify;
mod classify_submission;
mod judge;
mod judge_submission;
mod persist;
mod repeat;
mod resolve;
mod runs_submitted;
mod source_results;
mod subject_key;
mod submit;
mod unread_parts;

#[cfg(test)]
mod tests;

pub(crate) use classified::{Claim, Classified};
pub use classify_submission::{ClassifySubmission, Content};
pub use judge_submission::JudgeSubmission;
pub(crate) use runs_submitted::RunsSubmitted;
pub use subject_key::SubjectKey;
pub(crate) use submit::Submit;
pub(crate) use unread_parts::UnreadParts;
