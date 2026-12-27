use serde::{Deserialize, Serialize};

/// The interactive work: bulk work and judges aren't counted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Queue {
    /// Those that run on this server; from an older server, also those that
    /// wait.
    pub items_in_flight: usize,
    /// Those that wait in the database and that this server may run. Unset
    /// from older servers.
    #[serde(default)]
    pub items_waiting: Option<usize>,
    /// The limit on the waiting ones; `0` = unlimited.
    pub max_pending: usize,
    pub slots_total: usize,
    pub slots_busy: usize,
    pub slots_waiting: usize,
}
