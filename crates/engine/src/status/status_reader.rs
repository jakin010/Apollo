use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use apollo_policy::Policy;

use crate::admission::{LineNumbers, Taken};
use crate::blocklist::Blocklists;
use crate::dto::budget_status::BudgetStatus;
use crate::dto::engine_status::EngineStatus;
use crate::dto::model_status::ModelStatus;
use crate::dto::{BlocklistStatus, JudgeStatus, PlaceStatus};
use crate::ext::ConfigExt;
use crate::judge::SecretWatch;
use crate::limits::memory;
use crate::live::Live;
use crate::metrics::Metrics;
use crate::models::MemoryBudget;

/// Reads the new path's [`EngineStatus`] from one snapshot, the tasks that run
/// here, and the blocklists' copies and counters, with what waits in the
/// database, the lists' versions there and the watch of the subject secret when
/// given. It asks the database nothing itself.
pub(crate) struct StatusReader<'a> {
    live: &'a Live,
    taken: Taken,
    line: Option<LineNumbers>,
    blocklists: &'a Blocklists,
    counters: &'a Metrics,
    stored_versions: BTreeMap<String, u64>,
    secret_watch: Option<&'a Arc<SecretWatch>>,
}

impl<'a> StatusReader<'a> {
    pub(crate) fn new(
        live: &'a Live, taken: Taken, blocklists: &'a Blocklists, counters: &'a Metrics,
    ) -> Self {
        Self {
            live,
            taken,
            line: None,
            blocklists,
            counters,
            stored_versions: BTreeMap::new(),
            secret_watch: None,
        }
    }

    /// Reads `line` as what waits in the database; without it, nothing waits.
    pub(crate) fn with_line(mut self, line: Option<LineNumbers>) -> Self {
        self.line = line;
        self
    }

    /// Reads `stored_versions` as the lists' versions in the database, by
    /// name; a list left out has none to show.
    pub(crate) fn with_stored_versions(mut self, stored_versions: BTreeMap<String, u64>) -> Self {
        self.stored_versions = stored_versions;
        self
    }

    /// Reads the judges' states under `secret_watch`; without one, no judge is
    /// ready.
    pub(crate) fn with_secret_watch(mut self, secret_watch: Option<&'a Arc<SecretWatch>>) -> Self {
        self.secret_watch = secret_watch;
        self
    }

    pub(crate) fn read(&self) -> EngineStatus {
        let live = self.live;
        let taken = &self.taken;
        let line = self.line.as_ref();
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
                    admitted: taken.models.get(label).copied().unwrap_or(0),
                    loads: worker.as_ref().map_or(0, |w| w.loads),
                    classified: worker.as_ref().map_or(0, |w| w.classified),
                    last_used: worker.as_ref().and_then(|w| w.last_used),
                }
            })
            .collect();
        EngineStatus {
            device: live.config.app.device,
            in_flight: taken.in_flight,
            waiting: line.map_or(0, |line| line.interactive),
            max_pending: live.max_pending,
            bulk_in_flight: taken.bulk,
            bulk_waiting: line.map_or(0, |line| line.bulk),
            max_pending_bulk: live.max_pending_bulk,
            places: PlaceStatus::all(line.map_or(&[], |line| &line.lines)),
            memory_bytes: memory::current_memory_bytes(),
            max_memory_bytes: live.max_memory_bytes,
            models,
            budgets: self.budgets(),
            blocklists: self.blocklists(),
            judges: self.judges(),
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

    /// Every configured judge.
    pub(crate) fn judges(&self) -> Vec<JudgeStatus> {
        self.live
            .judges
            .all()
            .into_iter()
            .map(|(name, judge)| {
                let counted = self.line.as_ref().and_then(|line| line.judges.get(&name));
                let counted = counted.copied().unwrap_or_default();
                JudgeStatus {
                    name: name.to_string(),
                    state: judge.state(self.secret_watch.map(Arc::as_ref), self.blocklists),
                    policy_revision: judge.policy().map(Policy::revision),
                    warnings: judge.warnings().iter().map(ToString::to_string).collect(),
                    queued: counted.waiting,
                    unfinished: counted.unfinished,
                    max_queued: judge.max_queued as usize,
                    running: self.taken.of_judge(&name).running,
                    done: judge.cell.done(),
                    failed: judge.cell.failed(),
                    cancelled: judge.cell.cancelled(),
                    deadline_misses: judge.cell.deadline_misses(),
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
}
