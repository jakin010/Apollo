use serde::{Deserialize, Serialize};

/// The bulk work, which has limits of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Bulk {
    /// Those that run on this server; from an older server, also those that
    /// wait. Judges aren't counted: each has a limit of its own.
    pub items_in_flight: usize,
    /// Those that wait in the database and that this server may run, judges
    /// not counted. Unset from older servers.
    #[serde(default)]
    pub items_waiting: Option<usize>,
    /// The limit on the waiting ones; `0` = unlimited.
    pub max_pending: usize,
    /// The slots of `Queue::slots_total` that bulk items and judges hold, and
    /// the tasks of both that wait for one.
    pub slots_busy: usize,
    pub slots_waiting: usize,
}
