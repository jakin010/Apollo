//! What a step does, by what its model gives: `classify` (scores) and
//! `read` (text).

mod classify;
mod read;

pub(super) use classify::ClassifyStep;
pub(super) use read::ReadStep;
