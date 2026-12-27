//! Which tasks this node runs, and under which claim: the new path's
//! scheduler. Every run holds a claim, a token written with its task (by
//! the submission that stored it here, or by a claim of this scheduler), and
//! each of its writes lands only while the claim is still that token. The
//! claims are renewed every third of the lease; a claim found lost stops its
//! run, and a run with no renewal confirmed for 5/6 of the lease hands its
//! claim back once the database answers. A lease that lapsed is taken over
//! by a claim pass, and its task reruns under its stored revision, keeping
//! the steps an earlier run finished. A claim given up is taken again by a
//! later pass, also on SQLite, where a pass after the start's takes no other
//! claim. A node that drains takes no work over;
//! a stop hands its claims back, and a start resumes what a crash left.
//!
//! - `scheduler` — [`Scheduler`]: what it runs on, and the runs it holds
//! - `claim`     — the claim pass, and running a claimed task as a
//!   `TaskRun` under its stored revision and claim, once it has one of the
//!   `[app].max_concurrent` run slots
//! - `contact`   — [`Contact`]: whether this node is in touch with the
//!   database, shared with the outbox delivery
//! - `takeover`  — the takeover loop, which claims a pass takes, whether
//!   this node is in touch with the database, and the tasks a takeover fails
//! - `hand_back` — handing claims back for another instance
//! - `drain`     — draining for a stop: what a pass still takes, the claims
//!   handed back at once, waiting for the runs, and the stop's hand-back
//! - `recover`   — startup recovery: the tasks and FINISHED events a stop or
//!   crash left
//! - `lease`     — [`RunLease`]: one run's claim, whether it still holds,
//!   why the run was stopped, and the timer of its task's deadline
//! - `run_slots` — [`RunSlots`]: the `[app].max_concurrent` run slots,
//!   and the line of each work class waiting for one
//! - `line`      — `Line`: takes work from the line in the database for each
//!   free slot. Nothing uses it yet
//! - `can_run`   — whether this node can run a waiting task now
//! - `clean_up`  — what the clean-up asks of it, and ending a task outside
//!   its run. Nothing uses it yet
//! - `model_counts` — `ModelCounts`: the tasks held with each model
//! - `revision_cache` — `RevisionCache`: the plans and policies that waiting
//!   tasks run
//! - `renewal`   — renewing the claims, and the deadlines of runs whose
//!   renewals aren't confirmed

#[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
mod can_run;
mod claim;
mod clean_up;
mod contact;
mod drain;
mod hand_back;
mod lease;
#[cfg_attr(
    not(test),
    expect(dead_code, unused_imports, reason = "step 5 calls it")
)]
mod line;
#[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
mod model_counts;
mod recover;
mod renewal;
#[cfg_attr(not(test), expect(dead_code, reason = "step 5 calls it"))]
mod revision_cache;
mod run_slots;
mod scheduler;
mod takeover;

#[cfg(test)]
mod tests;

pub(crate) use contact::Contact;
pub(crate) use lease::{Registered, RunLease, StopCause};
pub(crate) use run_slots::{RunSlot, RunSlots};
pub(crate) use scheduler::Scheduler;
