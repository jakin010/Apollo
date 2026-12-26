use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::task::Task;

use super::{NewJudge, NewTask};
use crate::{Lease, TaskLease};

/// The columns in which the rows of [`create_task`] and [`store_task`] differ.
///
/// [`create_task`]: crate::TaskStore::create_task
/// [`store_task`]: crate::TaskStore::store_task
pub(crate) struct TaskStart {
    pub(crate) state: TaskState,
    pub(crate) attempts: u32,
    pub(crate) place: String,
    pub(crate) run_on: Option<String>,
    pub(crate) claim: Option<String>,
    pub(crate) holder: Option<String>,
    /// `lease_until`, from now on the database's clock; `None` stores none.
    pub(crate) lease_for: Option<Duration>,
    pub(crate) started: bool,
    /// `deadline_at`, likewise.
    pub(crate) deadline: Option<Duration>,
    pub(crate) pin: Option<String>,
}

impl TaskStart {
    /// The start of a task for today's claims: it stays as `task` says, also
    /// with a claim.
    pub(crate) fn from_task(
        task: &Task, judge: Option<&NewJudge>, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Self {
        Self {
            state: task.state,
            attempts: task.attempts,
            place: task.place.to_string(),
            run_on: None,
            claim: lease.map(|l| l.token.to_string()),
            holder: lease.map(Lease::holder),
            lease_for: lease.map(|l| l.ttl),
            started: false,
            deadline: judge.map(|j| j.deadline),
            pin: pin.map(str::to_string),
        }
    }

    /// The start of a task of the line, which ends after `ends_in`: held with
    /// a lease, waiting without one.
    pub(crate) fn from_new(
        new: &NewTask, ends_in: Duration, lease: Option<&TaskLease<'_>>,
    ) -> Self {
        Self {
            state: match lease {
                Some(_) => TaskState::Processing,
                None => TaskState::Queued,
            },
            attempts: 0,
            place: new.place.to_string(),
            run_on: new.run_on.as_ref().map(ToString::to_string),
            claim: lease.map(|l| l.token.to_string()),
            holder: lease.map(|l| l.holder.to_string()),
            lease_for: Some(lease.map_or(new.head_start, |l| l.ttl)),
            started: lease.is_some(),
            deadline: Some(ends_in),
            pin: new.pin.clone(),
        }
    }
}
