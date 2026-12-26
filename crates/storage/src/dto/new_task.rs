use std::time::Duration;

use apollo_domain::place::{Place, RunOn};

use super::NewJudge;

/// Where and until when a new task waits, beside the [`Task`] itself, for
/// [`TaskStore::store_task`](crate::TaskStore::store_task).
///
/// [`Task`]: apollo_domain::task::Task
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTask {
    /// Where its first stage may run.
    pub place: Place,
    /// The request's own rule for where to run.
    pub run_on: Option<RunOn>,
    /// How long the task may take, from its store on. A Judge task has the
    /// deadline of its [`NewJudge`] instead.
    pub max_wait: Duration,
    /// How long a waiting task that prefers a helper place is kept for the
    /// helpers there, before a main may take it. Zero for work no helper can
    /// take.
    pub head_start: Duration,
    /// The main its input is local to.
    pub pin: Option<String>,
}

impl NewTask {
    /// How long after its store the task ends.
    pub(crate) fn ends_in(&self, judge: Option<&NewJudge>) -> Duration {
        judge.map_or(self.max_wait, |judge| judge.deadline)
    }
}
