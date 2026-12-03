//! The load figure load balancers read, and whether this instance is in
//! touch with a shared database. A sampler takes both every second into the
//! [`Lifecycle`](crate::Lifecycle), so probes read them without waiting on anything.
//!
//! - **Utilization** (0 to 1) is how close the instance is to refusing work:
//!   inputs in flight over `[app].max_pending`, or memory in use over
//!   `[app].max_memory`, whichever is higher. Without a `max_pending`, the
//!   busy and waiting slots over all slots stand in for the queue. It rises at
//!   once and falls with a time constant of 5 s.
//! - **Weight** is `100·(1−u)` in steps of 5, from 1 to 100; 1 while the
//!   database is stale, and 0 when not ready.
//! - **Degraded:** `load` from `[health].degraded_at` until 0.15 below it
//!   (or half of it, if higher), each state held at least 10 s; `database`
//!   while the database is stale.
//! - **Database** (shared only): stale 5 s after a call to it failed or timed
//!   out, or with no answer for two leases; ok again after a third of a lease
//!   in touch.

mod contact;
mod inputs;
mod load_snapshot;
mod sampler;

#[cfg(test)]
mod tests;

pub(crate) use contact::Contact;
pub(crate) use inputs::Inputs;
pub use load_snapshot::{DEGRADED, LoadSnapshot};
pub(crate) use sampler::Sampler;
