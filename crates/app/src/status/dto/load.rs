use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Load {
    /// 0 to 1: how close the server is to refusing work.
    pub utilization: f64,
    /// The weight for load balancers (0 when not ready).
    pub weight: u32,
    /// `load`, `database`, or none.
    pub degraded: Vec<String>,
    /// The shared database: `ok` or `stale`; `n/a` when not shared.
    pub database: String,
}
