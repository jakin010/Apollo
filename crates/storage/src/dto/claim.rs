use std::time::Duration;

use crate::error::Result;
use crate::ext::StoredIntExt;

/// What a claim of a task tells its new holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    /// The task's attempts, this claim's included when it counts one.
    pub attempts: u32,
    /// The time left until the task's deadline on the database's clock, zero
    /// once it has passed. `None` without a deadline.
    pub deadline_in: Option<Duration>,
}

impl Claim {
    /// From the stored attempts and the milliseconds left until the deadline,
    /// negative once it has passed.
    pub(crate) fn from_stored(attempts: i64, deadline_in_ms: Option<i64>) -> Result<Self> {
        Ok(Self {
            attempts: attempts.stored()?,
            deadline_in: deadline_in_ms.map(|ms| Duration::from_millis(ms.max(0).unsigned_abs())),
        })
    }
}
