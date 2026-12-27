use std::time::Duration;

#[cfg(unix)]
use apollo_domain::SystemTimeExt;
#[cfg(unix)]
use apollo_engine::lifecycle::{Engine, Phase};
use serde::{Deserialize, Serialize};

#[cfg(unix)]
use super::ServerInfo;
use super::dto::{
    Blocklist, Bulk, DisabledPlan, Judge, Load, Memory, Model, Place, Queue, Tasks, Webhook,
};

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
    /// The configured `[app].device`: the default of models without their own.
    pub device: String,
    pub memory: Memory,
    pub queue: Queue,
    /// Unset from older servers, whose `queue` counts all work.
    #[serde(default)]
    pub bulk: Option<Bulk>,
    /// What waits at each place: `any` and `main`, and `other` for work at a
    /// place the server's config doesn't name. Empty from older servers.
    #[serde(default)]
    pub places: Vec<Place>,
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
    /// The configured judges, in name order. Empty from older servers.
    #[serde(default)]
    pub judges: Vec<Judge>,
    pub models: Vec<Model>,
    /// The plans a failed `stop_if` check disabled, in name order. Empty from
    /// older servers.
    #[serde(default)]
    pub disabled_plans: Vec<DisabledPlan>,
}

impl StatusReport {
    /// Combine the static server facts with the engine's live state.
    #[cfg(unix)]
    pub(crate) async fn from_engine(engine: &Engine, info: &ServerInfo) -> Self {
        let s = engine.status_with_stored().await;
        let config = engine.config();
        let (generation, loaded_at) = engine.config_generation();
        let lc = engine.lifecycle();
        let phase = lc.phase();
        let load = lc.load();
        let disabled_plans = DisabledPlan::all_in(&s);
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            started_at: info.started_at.unix_secs() as u64,
            phase: Some(phase.name().to_string()),
            step: match phase {
                Phase::Starting(step) => Some(step.name().to_string()),
                _ => None,
            },
            drained: Some(lc.drained()),
            listen: info.listen.clone(),
            tls: info.tls,
            mutual_tls: info.mutual_tls,
            auth: info.auth,
            config_file: info.config_file.clone(),
            config_generation: Some(generation),
            config_loaded_at: Some(loaded_at.unix_secs() as u64),
            database: info.database.clone(),
            log_file: info.log_file.clone(),
            device: s.device.to_string(),
            memory: Memory::from(&s),
            queue: Queue {
                items_in_flight: s.in_flight,
                items_waiting: Some(s.waiting),
                max_pending: s.max_pending,
                slots_total: load.slots_total,
                slots_busy: load.slots_busy,
                slots_waiting: load.slots_waiting,
            },
            bulk: Some(Bulk {
                items_in_flight: s.bulk_in_flight,
                items_waiting: Some(s.bulk_waiting),
                max_pending: s.max_pending_bulk,
                slots_busy: load.bulk.slots_busy,
                slots_waiting: load.bulk.slots_waiting,
            }),
            places: s.places.into_iter().map(Place::from).collect(),
            load: Some(Load {
                utilization: load.utilization,
                weight: load.weight(lc.ready()),
                degraded: load.degraded().into_iter().map(String::from).collect(),
                database: load.database.name().to_string(),
            }),
            tasks: s.stored.map(|c| c.tasks.into()),
            webhook: config
                .webhook
                .as_ref()
                .filter(|w| w.enabled)
                .map(|w| Webhook {
                    url: w.url.clone(),
                    pending: s.stored.and_then(|c| c.webhooks_pending),
                }),
            blocklists: Some(s.blocklists.into_iter().map(Blocklist::from).collect()),
            judges: s.judges.into_iter().map(Judge::from).collect(),
            models: s.models.into_iter().map(Model::from).collect(),
            disabled_plans,
        }
    }

    /// Per-model throughput since `prev`, a report taken `elapsed` earlier. Empty
    /// when the server restarted in between (its counters started over).
    pub(crate) fn rates_since(&self, prev: &Self, elapsed: Duration) -> Rates {
        let secs = elapsed.as_secs_f64();
        if secs <= 0.0 || prev.pid != self.pid {
            return Rates::new();
        }
        self.models
            .iter()
            .filter_map(|m| {
                let before = prev.models.iter().find(|p| p.label == m.label)?;
                let done = m.classified.checked_sub(before.classified)?;
                Some((m.label.clone(), done as f64 / secs))
            })
            .collect()
    }
}

/// Images classified per second, per model label, between two reports.
pub(crate) type Rates = std::collections::BTreeMap<String, f64>;
