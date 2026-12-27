//! Which tasks this main runs, and under which claim. Work waits in the
//! database without a claim. A main holds a task only when it has a free slot
//! for it: one it just accepted, or one its line takes. Every run holds a claim,
//! a token written with its task, and each of its writes lands only while the
//! claim is still that token. The claims are renewed every third of the lease; a
//! claim found gone stops its run. Where other mains may use the database, a run
//! with no renewal confirmed for 5/6 of the lease gives its task back once the
//! database answers. A task whose claim ran out is freed by the clean-up, and
//! reruns under its stored revision, keeping the steps an earlier run finished. A
//! main that drains takes no work; a stop gives its tasks back.
//!
//! - `scheduler` — [`Scheduler`]: what it runs on, and the runs it holds
//! - `run`       — running a held task as a `TaskRun` under its stored revision
//!   and claim, and finishing it
//! - `runs_submitted` — what a submission asks of it: a slot for a new task
//! - `line`      — `Line`: takes work from the line in the database for each
//!   free slot
//! - `line_runs` — what the line asks of it
//! - `can_run`   — whether this main can run a waiting task now
//! - `pauses`    — `Pauses`: the tasks given back because of an error
//! - `held_claims` — [`HeldClaims`]: the claims this process holds, renewed,
//!   stopped and given back
//! - `held_lease` — [`HeldLease`]: one claim, whether it still holds, and why
//!   the work under it was stopped
//! - `contact`   — [`Contact`]: whether this main is in touch with the
//!   database, shared with the outbox delivery and the periodic work
//! - `clean_up`  — what the clean-up asks of it, and ending a task outside
//!   its run
//! - `cancel`    — ending a waiting task whose cancel was asked
//! - `drain`     — when it takes no more work, waiting for the runs, and the
//!   stop's hand-back
//! - `recover`   — what a start does before it serves, and the loops it begins
//! - `run_slots` — [`RunSlots`]: the `[app].max_concurrent` run slots
//! - `start`     — [`Start`]: the slot and models a run holds
//! - `model_counts` — `ModelCounts`: the tasks held with each model
//! - `revision_cache` — `RevisionCache`: the plans and policies that waiting
//!   tasks run

mod can_run;
mod cancel;
mod clean_up;
mod contact;
mod drain;
mod held_claims;
mod held_lease;
mod line;
mod line_runs;
mod model_counts;
mod pauses;
mod recover;
mod revision_cache;
mod run;
mod run_slots;
mod runs_submitted;
mod scheduler;
mod start;

#[cfg(test)]
mod tests;

pub(crate) use contact::Contact;
pub(crate) use held_claims::HeldClaims;
pub(crate) use held_lease::{HeldLease, StopCause};
pub(crate) use run_slots::{RunSlot, RunSlots};
pub(crate) use scheduler::Scheduler;
pub(crate) use start::Start;
