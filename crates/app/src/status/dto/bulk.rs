use serde::{Deserialize, Serialize};

/// The bulk work, which has limits of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Bulk {
    /// Judges aren't counted: each has its own line.
    pub items_in_flight: usize,
    /// `0` = unlimited.
    pub max_pending: usize,
    /// The slots of `Queue::slots_total` that bulk items and judges hold, and
    /// their runs waiting for one.
    pub slots_busy: usize,
    pub slots_waiting: usize,
}
