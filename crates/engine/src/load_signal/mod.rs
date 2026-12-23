//! The load figure load balancers read, and whether this instance is in
//! touch with a shared database. A sampler takes both every second into the
//! [`Lifecycle`](crate::Lifecycle), so probes read them without waiting on anything.
//!
//! - **Utilization** (0 to 1) is how close the instance is to refusing
//!   interactive work: interactive tasks in flight over `[app].max_pending`,
//!   or memory in use over `[app].max_memory`, whichever is higher. Without a
//!   `max_pending`, the slots interactive runs hold or wait for, over all
//!   slots, stand in for the queue. It rises at once and falls with a time
//!   constant of 5 s.
//! - **Weight** is `100·(1−u)` in steps of 5, from 1 to 100; 1 while the
//!   database is stale, and 0 when not ready.
//! - **Degraded:** `load` from `[health].degraded_at` until 0.15 below it
//!   (or half of it, if higher), each state held at least 10 s; `database`
//!   while the database is stale.
//! - **Database** (shared only): stale 5 s after a call to it failed or timed
//!   out, or with no answer for two leases; ok again after a third of a lease
//!   in touch.
//! - **Bulk** work and the **judges** (queued and running tasks, deadline
//!   misses) are shown apart. They raise the utilization only by the memory
//!   they use.

mod contact;
mod inputs;
mod load_snapshot;
mod sampler;

#[cfg(test)]
mod tests;

pub(crate) use contact::Contact;
pub(crate) use inputs::Inputs;
pub use load_snapshot::{BulkLoad, DEGRADED, LoadSnapshot};
pub(crate) use sampler::Sampler;
