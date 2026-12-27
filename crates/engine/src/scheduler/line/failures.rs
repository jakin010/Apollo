use std::collections::HashSet;
use std::fmt::Display;

/// What of the line's work with the database failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Failure {
    Look,
    /// Whether a task can run here couldn't be read.
    Read,
    Take,
    GiveBack,
    /// The check of what is remembered.
    Check,
}

/// Logs each kind of [`Failure`] when it begins, not at every wake-up it lasts.
#[derive(Default)]
pub(super) struct Failures {
    before: HashSet<Failure>,
    now: HashSet<Failure>,
}

impl Failures {
    /// `task` is the id of the task it is about, if it is about one.
    pub(super) fn note(&mut self, failure: Failure, task: &str, error: &dyn Display) {
        if !self.now.insert(failure) || self.before.contains(&failure) {
            return;
        }
        match failure {
            Failure::Look => tracing::warn!(%error, "could not look at the waiting tasks"),
            Failure::Read => {
                tracing::warn!(%task, %error, "could not read what a waiting task needs");
            }
            Failure::Take => tracing::warn!(%task, %error, "could not take a waiting task"),
            Failure::GiveBack => {
                tracing::warn!(%task, %error, "could not give a task back into the line");
            }
            Failure::Check => {
                tracing::warn!(%error, "could not check which tasks still wait");
            }
        }
    }

    pub(super) fn end_wake_up(&mut self) {
        self.before = std::mem::take(&mut self.now);
    }
}
