use serde::{Deserialize, Serialize};

/// The interactive work: bulk work and judges aren't counted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Queue {
    pub items_in_flight: usize,
    /// `0` = unlimited.
    pub max_pending: usize,
    pub slots_total: usize,
    pub slots_busy: usize,
    pub slots_waiting: usize,
}
