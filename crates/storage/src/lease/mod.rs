//! Task leases: which instance runs a task, and until when.
//!
//! A task's claim is a random token, written when an instance creates the task
//! or takes it over. The runner renews it while it runs, and its writes only
//! apply while the claim is still its token (a [`Fence`]), so an instance whose
//! lease another took over can't overwrite the new runner's work. Lease times
//! come from the database's clock, never an instance's.

mod claim_mode;
mod delivery;
mod fence;
mod holder;
mod lease;
mod task_lease;

pub use claim_mode::ClaimMode;
pub use delivery::Delivery;
pub use fence::Fence;
pub use holder::{Holder, ParseHolderError};
pub use lease::Lease;
pub use task_lease::TaskLease;
