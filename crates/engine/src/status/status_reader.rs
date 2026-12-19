use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use crate::admission::Admission;
use crate::blocklist::Blocklists;
use crate::dto::BlocklistStatus;
use crate::dto::budget_status::BudgetStatus;
use crate::dto::engine_status::EngineStatus;
use crate::dto::model_status::ModelStatus;
use crate::ext::ConfigExt;
use crate::limits::memory;
use crate::live::Live;
use crate::metrics::{Metrics, Writer};
use crate::models::MemoryBudget;

/// A memory budget gauge: its name, its help and the figure it shows.
type BudgetGauge = (&'static str, &'static str, fn(&BudgetStatus) -> Option<u64>);

const BUDGET_GAUGES: [BudgetGauge; 4] = [
    (
        "apollo_memory_budget_limit_bytes",
        "The memory budget's limit: max_memory capped by the RAM (unified), max_memory or the RAM (cpu), or the device's total memory (cuda).",
        |b| b.limit_bytes,
    ),
    (
        "apollo_memory_budget_footprint_bytes",
        "What the memory budget holds now: the process's phys_footprint on macOS (unified, and cpu on an Intel Mac) or its resident set size on Linux (cpu), or total minus free memory (cuda).",
        |b| b.footprint_bytes,
    ),
    (
        "apollo_memory_budget_metal_bytes",
        "The unified budget's Metal part: what the Metal device has allocated.",
        |b| b.metal_bytes,
    ),
    (
        "apollo_memory_budget_metal_limit_bytes",
        "The Metal device's recommendedMaxWorkingSetSize, which the Metal part is held to.",
        |b| b.metal_limit_bytes,
    ),
];

/// Reads the new path's [`EngineStatus`] from one snapshot, the places its
/// tasks hold, and the blocklists' copies and counters, with the lists'
/// versions in the database when given.
pub(crate) struct StatusReader<'a> {
    live: &'a Live,
    admission: &'a Admission,
    blocklists: &'a Blocklists,
    counters: &'a Metrics,
    stored_versions: BTreeMap<String, u64>,
}

impl<'a> StatusReader<'a> {
    pub(crate) fn new(
        live: &'a Live, admission: &'a Admission, blocklists: &'a Blocklists, counters: &'a Metrics,
    ) -> Self {
        Self {
            live,
            admission,
            blocklists,
            counters,
            stored_versions: BTreeMap::new(),
        }
    }

    /// Reads `stored_versions` as the lists' versions in the database, by
    /// name; a list left out has none to show.
    pub(crate) fn with_stored_versions(mut self, stored_versions: BTreeMap<String, u64>) -> Self {
        self.stored_versions = stored_versions;
        self
    }

    pub(crate) fn read(&self) -> EngineStatus {
        let live = self.live;
        let admitted = self.admission.admitted();
        let models = live
            .config
            .models
            .iter()
            .map(|(label, cfg)| {
                let handle = live.workers.get(label);
                let worker = handle.as_ref().map(|h| h.snapshot());
                ModelStatus {
                    label: label.clone(),
                    repo: cfg.repo.clone(),
                    path: cfg.path.clone(),
                    architecture: cfg.architecture.as_str().to_string(),
                    enabled: cfg.enabled,
                    device: handle.as_ref().and_then(|h| h.device().spec()),
                    loaded: worker.as_ref().is_some_and(|w| w.loaded),
                    keep_in_memory: cfg.keep_in_memory,
                    batch: cfg.max_concurrent.max(1) as usize,
                    input_size: worker.as_ref().and_then(|w| w.input_size),
                    queued_jobs: worker.as_ref().map_or(0, |w| w.queued_jobs),
                    admitted: admitted.get(label).copied().unwrap_or(0),
                    loads: worker.as_ref().map_or(0, |w| w.loads),
                    classified: worker.as_ref().map_or(0, |w| w.classified),
                    last_used: worker.as_ref().and_then(|w| w.last_used),
                }
            })
            .collect();
        EngineStatus {
            device: live.config.app.device,
            in_flight: self.admission.in_flight(),
            max_pending: live.max_pending,
            memory_bytes: memory::current_memory_bytes(),
            max_memory_bytes: live.max_memory_bytes,
            models,
            budgets: self.budgets(),
            blocklists: self.blocklists(),
            disabled_plans: live
                .catalog
                .disabled()
                .into_iter()
                .map(|(name, reason)| (name, reason.to_string()))
                .collect(),
            restart_required: live.restart_required.clone(),
            stored: None,
        }
    }

    /// Each configured list's copy, its version in the database and its
    /// failed syncs.
    fn blocklists(&self) -> Vec<BlocklistStatus> {
        self.live
            .config
            .configured_lists()
            .into_keys()
            .map(|name| {
                let copy = self.blocklists.handle(&name).copy();
                BlocklistStatus {
                    version: copy.as_ref().map(|c| c.version()),
                    entries: copy.as_ref().map_or(0, |c| c.len()),
                    stored_version: self.stored_versions.get(&name).copied(),
                    sync_failures: self
                        .counters
                        .blocklist(&name)
                        .sync_failures
                        .load(Ordering::Relaxed),
                    list: name,
                }
            })
            .collect()
    }

    /// The memory budgets, each with the models whose worker has a device
    /// open on it.
    fn budgets(&self) -> Vec<BudgetStatus> {
        let mut models = Vec::new();
        let mut devices = Vec::new();
        for label in self.live.config.models.keys() {
            let Some(handle) = self.live.workers.get(label) else {
                continue;
            };
            let opened = handle.device();
            if let (Some(spec), Some(device)) = (opened.spec(), opened.device()) {
                models.push((label.clone(), spec));
                devices.push((spec, device));
            }
        }
        MemoryBudget::read(self.live.max_memory_bytes, &devices).statuses(&models)
    }

    /// The new path's model and budget metrics: each model's device, and
    /// each budget's limit and footprint, from `status` read before.
    pub(crate) fn write_metrics(&self, status: &EngineStatus, out: &mut Writer) {
        out.family(
            "apollo_model_device",
            "gauge",
            "1 for the device the model's worker has open (auto resolved).",
        );
        for label in self.live.config.models.keys() {
            if let Some(handle) = self.live.workers.get(label) {
                handle.device().write_sample(out, label);
            }
        }
        for (name, help, value) in BUDGET_GAUGES {
            out.family(name, "gauge", help);
            for budget in &status.budgets {
                if let Some(bytes) = value(budget) {
                    out.sample(name, &[("budget", &budget.name)], bytes as f64);
                }
            }
        }
    }
}
