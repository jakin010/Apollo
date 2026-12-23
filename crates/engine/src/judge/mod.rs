//! The judges of a config: each one's policy, compiled against the models
//! that run, its limits, and whether it can take work, which also depends on
//! the subject secret, and what it counts.

mod judge;
mod judge_cell;
mod judge_state;
mod judges;
mod secret_watch;

#[cfg(test)]
mod tests;

pub(crate) use judge::Judge;
pub(crate) use judge_cell::JudgeCell;
pub use judge_state::JudgeState;
pub(crate) use judges::Judges;
pub(crate) use secret_watch::SecretWatch;
