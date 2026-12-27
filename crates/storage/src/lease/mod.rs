//! Task leases: which machine runs a task, and until when.
//!
//! A task's claim is a random token, written when a machine takes the task from
//! the line, or stores a new one to run at once. The holder renews it while it
//! runs, and its writes only apply while the claim is still its token (a
//! [`Fence`]), so one whose task was freed can't overwrite the work of the next.
//! Lease times come from the database's clock, never a machine's.

mod claim_mode;
mod delivery;
mod fence;
mod holder;
mod lease;

pub use claim_mode::ClaimMode;
pub use delivery::Delivery;
pub use fence::Fence;
pub use holder::{Holder, ParseHolderError};
pub use lease::Lease;
