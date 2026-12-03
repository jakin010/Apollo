use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::dto::{Blocklist, Load, Memory, Model, Queue, Tasks, Webhook};

/// Everything `apollo status` shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct StatusReport {
    pub version: String,
    pub pid: u32,
    /// Unix seconds.
    pub started_at: u64,
    /// `starting`, `serving`, `draining` or `stopping`, and while starting
    /// the step (`loading models`). Unset from older servers.
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub step: Option<String>,
    /// Taken out of rotation with `apollo drain`. Unset from older servers.
    #[serde(default)]
    pub drained: Option<bool>,
    pub listen: String,
    pub tls: bool,
    pub mutual_tls: bool,
    pub auth: bool,
    pub config_file: Option<String>,
    /// Configs applied since start (1 = the startup config) and when the
    /// running one was applied (unix seconds). Unset from older servers.
    #[serde(default)]
    pub config_generation: Option<u64>,
    #[serde(default)]
    pub config_loaded_at: Option<u64>,
    pub database: String,
    /// Where a `--daemon` server logs (foreground servers log to their terminal).
    pub log_file: Option<String>,
    pub device: String,
    pub memory: Memory,
    pub queue: Queue,
    /// What load balancers see. Unset from older servers.
    #[serde(default)]
    pub load: Option<Load>,
    /// `None` when the database did not answer in time.
    pub tasks: Option<Tasks>,
    pub webhook: Option<Webhook>,
    /// The blocklists in the database the models match against. Unset from
    /// older servers.
    #[serde(default)]
    pub blocklists: Option<Vec<Blocklist>>,
    pub models: Vec<Model>,
}

/// Images classified per second, per model label, between two reports.
pub(crate) type Rates = std::collections::BTreeMap<String, f64>;

/// Per-model throughput between `prev` and `cur`, taken `elapsed` apart. Empty
/// when the server restarted in between (its counters started over).
pub(crate) fn rates(prev: &StatusReport, cur: &StatusReport, elapsed: Duration) -> Rates {
    let secs = elapsed.as_secs_f64();
    if secs <= 0.0 || prev.pid != cur.pid {
        return Rates::new();
    }
    cur.models
        .iter()
        .filter_map(|m| {
            let before = prev.models.iter().find(|p| p.label == m.label)?;
            let done = m.classified.checked_sub(before.classified)?;
            Some((m.label.clone(), done as f64 / secs))
        })
        .collect()
}
