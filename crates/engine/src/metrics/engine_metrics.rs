use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_domain::task::WorkClass;
use apollo_domain::{SystemTimeExt, TaskState};
use apollo_storage::store::Storage;

use super::{Histogram, ListMetrics, Metrics, ModelMetrics, Writer};
use crate::blocklist::Blocklists;
use crate::dto::budget_status::BudgetStatus;
use crate::dto::engine_status::EngineStatus;
use crate::dto::{JudgeStatus, StoredCounts, TaskCounts};
use crate::ext::ConfigExt;
use crate::judge::JudgeState;
use crate::live::Live;
use crate::{DEGRADED, Database, EngineError, Lifecycle, Phase};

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

/// A judge's metric with no other label: its name, its type, its help and the
/// figure it shows.
type JudgeFigure = (
    &'static str,
    &'static str,
    &'static str,
    fn(&JudgeStatus) -> u64,
);

const JUDGE_FIGURES: [JudgeFigure; 3] = [
    (
        "apollo_judge_queued",
        "gauge",
        "Judge tasks that wait in the database, whichever instance accepted them (counted once a second).",
        |j| j.queued as u64,
    ),
    (
        "apollo_judge_running",
        "gauge",
        "Judge tasks being judged by this instance, or whose judgement is being stored.",
        |j| j.running as u64,
    ),
    (
        "apollo_judge_deadline_misses_total",
        "counter",
        "Judge tasks this instance failed for their deadline.",
        |j| j.deadline_misses,
    ),
];

/// The new engine's counters and its metrics text. The refused-connection
/// counters live in the [`Lifecycle`], as the listeners that count them may
/// start before the engine.
pub(crate) struct EngineMetrics {
    lifecycle: Lifecycle,
    counters: Arc<Metrics>,
}

impl EngineMetrics {
    pub(crate) fn new(lifecycle: Lifecycle) -> Self {
        Self {
            lifecycle,
            counters: Arc::new(Metrics::new()),
        }
    }

    /// What the engine counts as work happens, shared with the parts that
    /// count into it.
    pub(crate) fn counters(&self) -> &Arc<Metrics> {
        &self.counters
    }

    /// Count a connection or request that `listener`'s allow list refused
    /// (`apollo_listener_refused_total`).
    pub(crate) fn note_refused(&self, listener: &'static str) {
        self.lifecycle.note_refused(listener);
    }

    /// The metrics in the Prometheus text format, from `status` read from
    /// `live`, waiting at most `limit` for the database. Without its counts,
    /// `apollo_tasks` and `apollo_webhooks_pending` are left out.
    pub(crate) async fn text_within(
        &self, live: &Live, status: &EngineStatus, store: &dyn Storage, blocklists: &Blocklists,
        limit: Duration,
    ) -> String {
        let stored = Self::stored_counts(live, store, limit).await;
        let mut out = Writer::default();
        self.instance_metrics(&mut out, live);
        self.queue_metrics(&mut out, status, stored.as_ref());
        self.place_metrics(&mut out, status);
        self.fetch_metrics(&mut out);
        self.delivery_metrics(&mut out, stored.as_ref());
        self.model_metrics(&mut out, status, live);
        Self::judge_metrics(&mut out, status);
        Self::budget_metrics(&mut out, status);
        self.blocklist_metrics(&mut out, live, blocklists);
        out.0
    }

    /// The task and outbox counts, or `None` when the database fails or
    /// doesn't answer within `limit`.
    async fn stored_counts(
        live: &Live, store: &dyn Storage, limit: Duration,
    ) -> Option<StoredCounts> {
        let counts = async {
            let mut tasks = TaskCounts::default();
            for (state, n) in store.count_tasks_by_state().await? {
                match state {
                    TaskState::Queued => tasks.queued = n,
                    TaskState::Processing => tasks.processing = n,
                    TaskState::Completed => tasks.completed = n,
                    TaskState::Failed => tasks.failed = n,
                    TaskState::Cancelled => tasks.cancelled = n,
                    TaskState::Deleted => tasks.deleted = n,
                }
            }
            let webhooks_pending = match live.webhook_target {
                Some(_) => Some(store.count_pending_events().await?),
                None => None,
            };
            Ok::<_, EngineError>(StoredCounts {
                tasks,
                webhooks_pending,
            })
        };
        match tokio::time::timeout(limit, counts).await {
            Ok(Ok(counts)) => Some(counts),
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "metrics: the database counts failed");
                None
            }
            Err(_) => {
                tracing::debug!(after = ?limit, "metrics: the database counts timed out");
                None
            }
        }
    }

    /// The version, the running config, the lifecycle and the load.
    fn instance_metrics(&self, out: &mut Writer, live: &Live) {
        out.family("apollo_build_info", "gauge", "Apollo's version.");
        out.sample(
            "apollo_build_info",
            &[("version", env!("CARGO_PKG_VERSION"))],
            1.0,
        );

        out.family(
            "apollo_config_generation",
            "gauge",
            "Configs applied since start (1 = the startup config).",
        );
        out.sample("apollo_config_generation", &[], live.generation as f64);
        out.family(
            "apollo_config_loaded_timestamp_seconds",
            "gauge",
            "When the running config was applied (unix seconds).",
        );
        out.sample(
            "apollo_config_loaded_timestamp_seconds",
            &[],
            live.loaded_at.unix_secs() as f64,
        );

        let lc = &self.lifecycle;
        // One reading of the state and one sample for every figure below, so
        // they agree.
        let (phase, drained, load) = (lc.phase(), lc.drained(), lc.load());
        let ready = phase.ready(drained);
        out.gauge(
            "apollo_ready",
            "1 while ready for work (what /readyz answers).",
            if ready { 1.0 } else { 0.0 },
        );
        out.family(
            "apollo_lifecycle_phase",
            "gauge",
            "1 for the phase the process is in: starting, serving, draining or stopping.",
        );
        for name in Phase::NAMES {
            let v = if name == phase.name() { 1.0 } else { 0.0 };
            out.sample("apollo_lifecycle_phase", &[("phase", name)], v);
        }
        out.gauge(
            "apollo_drained",
            "1 while taken out of rotation with apollo drain.",
            if drained { 1.0 } else { 0.0 },
        );
        out.gauge(
            "apollo_ready_strict",
            "1 while ready and in touch with the database, or it isn't shared (what /readyz/strict answers).",
            if load.ready_strict(ready) { 1.0 } else { 0.0 },
        );
        out.gauge(
            "apollo_utilization",
            "How close the instance is to refusing interactive work, from 0 to 1 (rises at once, falls over about 5 s).",
            load.utilization,
        );
        out.gauge(
            "apollo_lb_weight",
            "The weight for load balancers: 1 to 100, 1 while the database is stale, 0 when not ready.",
            load.weight(ready).into(),
        );
        out.family(
            "apollo_degraded",
            "gauge",
            "1 while degraded, by reason: load (utilization reached [health].degraded_at) or database (stale).",
        );
        let degraded = load.degraded();
        for reason in DEGRADED {
            let v = if degraded.contains(&reason) { 1.0 } else { 0.0 };
            out.sample("apollo_degraded", &[("reason", reason)], v);
        }
        if let Some(last_contact) = load.database.last_contact() {
            out.gauge(
                "apollo_database_up",
                "1 while in touch with the shared database, 0 while it is stale.",
                if matches!(load.database, Database::Ok { .. }) {
                    1.0
                } else {
                    0.0
                },
            );
            out.gauge(
                "apollo_database_last_contact_seconds",
                "Seconds since the shared database last answered.",
                last_contact.elapsed().as_secs_f64(),
            );
        }
    }

    /// Submissions, stored tasks, the tasks that run here and memory.
    fn queue_metrics(
        &self, out: &mut Writer, status: &EngineStatus, stored: Option<&StoredCounts>,
    ) {
        let m = &self.counters;
        out.counter_vec(
            "apollo_submissions_total",
            "Submissions, by outcome (accepted, existing, invalid, overloaded, error).",
            &["outcome"],
            &m.submissions,
        );
        out.counter_vec(
            "apollo_submissions_overloaded_total",
            "Overloaded submissions, by the limit that refused them (queue, memory, bulk, judge).",
            &["reason"],
            &m.overloaded,
        );

        out.gauge(
            "apollo_metrics_database_ok",
            "1 when the database answered this scrape's counts in time (apollo_tasks, apollo_webhooks_pending).",
            if stored.is_some() { 1.0 } else { 0.0 },
        );
        if let Some(stored) = stored {
            out.family(
                "apollo_tasks",
                "gauge",
                "Tasks in storage, by state (until retention purges them).",
            );
            let t = stored.tasks;
            for (state, n) in [
                ("queued", t.queued),
                ("processing", t.processing),
                ("completed", t.completed),
                ("failed", t.failed),
                ("cancelled", t.cancelled),
                ("deleted", t.deleted),
            ] {
                out.sample("apollo_tasks", &[("state", state)], n as f64);
            }
        }

        out.gauge(
            "apollo_items_in_flight",
            "Interactive tasks that run on this instance.",
            status.in_flight as f64,
        );
        out.gauge(
            "apollo_max_pending",
            "Limit on interactive tasks waiting in the database before submissions are rejected (0 = none).",
            status.max_pending as f64,
        );
        out.gauge(
            "apollo_bulk_in_flight",
            "Bulk Classify tasks that run on this instance (judge tasks are in apollo_judge_queued and apollo_judge_running).",
            status.bulk_in_flight as f64,
        );
        out.gauge(
            "apollo_max_pending_bulk",
            "Limit on bulk Classify tasks waiting in the database before more are rejected (0 = none).",
            status.max_pending_bulk as f64,
        );
        if let Some(used) = status.memory_bytes {
            out.gauge(
                "apollo_memory_bytes",
                "Memory the process uses (physical footprint on macOS, RSS elsewhere).",
                used as f64,
            );
        }
        if let Some(limit) = status.max_memory_bytes {
            out.gauge(
                "apollo_memory_limit_bytes",
                "The soft memory cap ([app].max_memory).",
                limit as f64,
            );
        }
    }

    /// What waits at each place, and what expired there.
    fn place_metrics(&self, out: &mut Writer, status: &EngineStatus) {
        let name = "apollo_place_waiting";
        out.family(
            name,
            "gauge",
            "Tasks that wait in the database, by place and class, whichever instance accepted them (counted once a second, up to a limit).",
        );
        for place in &status.places {
            for (class, n) in [
                (WorkClass::Interactive, place.interactive),
                (WorkClass::Bulk, place.bulk),
            ] {
                let labels = [("place", place.name), ("class", class.as_str())];
                out.sample(name, &labels, n as f64);
            }
        }
        let name = "apollo_place_oldest_waiting_seconds";
        out.family(
            name,
            "gauge",
            "How long ago the oldest task that waits at the place was accepted (0 when none waits).",
        );
        for place in &status.places {
            let age = place.oldest_age.unwrap_or_default();
            out.sample(name, &[("place", place.name)], age.as_secs_f64());
        }
        out.counter_vec(
            "apollo_tasks_expired_total",
            "Tasks this instance failed because their end time passed, waiting or running, by place.",
            &["place"],
            &self.counters.expired,
        );
    }

    /// Fetches and the result cache.
    fn fetch_metrics(&self, out: &mut Writer) {
        let m = &self.counters;
        out.counter(
            "apollo_fetch_bytes_total",
            "Bytes fetched for remote and local-file inputs.",
            m.fetch_bytes.load(Ordering::Relaxed),
        );
        out.histogram(
            "apollo_fetch_seconds",
            "Time to fetch an input.",
            &[("", &m.fetch_seconds)],
        );
        out.counter_vec(
            "apollo_fetch_failures_total",
            "Failed fetches, by kind (transient ones are retried).",
            &["kind"],
            &m.fetch_failures,
        );
        out.counter(
            "apollo_cache_hits_total",
            "Model results served from the result cache.",
            m.cache_hits.load(Ordering::Relaxed),
        );
    }

    /// Webhook deliveries, and what the listeners' allow lists refused.
    fn delivery_metrics(&self, out: &mut Writer, stored: Option<&StoredCounts>) {
        if let Some(pending) = stored.and_then(|s| s.webhooks_pending) {
            out.gauge(
                "apollo_webhooks_pending",
                "Finished tasks whose webhook event is not delivered yet.",
                pending as f64,
            );
        }
        out.counter_vec(
            "apollo_webhook_deliveries_total",
            "Webhook delivery attempts, by event and result.",
            &["event", "result"],
            &self.counters.webhook_deliveries,
        );
        out.counter_vec(
            "apollo_listener_refused_total",
            "Connections and requests refused by a listener's allow list, by listener.",
            &["listener"],
            self.lifecycle.refused(),
        );
    }

    /// Gauges for the configured models, counters for every model seen since
    /// start.
    fn model_metrics(&self, out: &mut Writer, status: &EngineStatus, live: &Live) {
        out.family(
            "apollo_model_device",
            "gauge",
            "1 for the device the model's worker has open (auto resolved).",
        );
        for s in &status.models {
            if let Some(device) = s.device {
                let device = device.to_string();
                out.sample(
                    "apollo_model_device",
                    &[("model", &s.label), ("device", &device)],
                    1.0,
                );
            }
        }
        out.family(
            "apollo_model_loaded",
            "gauge",
            "1 when the model's weights are in memory.",
        );
        for s in &status.models {
            let v = if s.loaded { 1.0 } else { 0.0 };
            out.sample("apollo_model_loaded", &[("model", &s.label)], v);
        }
        out.family(
            "apollo_model_queued_jobs",
            "gauge",
            "Requests waiting for the model's worker.",
        );
        for s in &status.models {
            let v = s.queued_jobs as f64;
            out.sample("apollo_model_queued_jobs", &[("model", &s.label)], v);
        }
        out.family(
            "apollo_model_items_admitted",
            "gauge",
            "Interactive tasks that run on this instance and use the model.",
        );
        for s in &status.models {
            let v = s.admitted as f64;
            out.sample("apollo_model_items_admitted", &[("model", &s.label)], v);
        }
        out.family(
            "apollo_model_utilization",
            "gauge",
            "Interactive tasks that run on this instance and use the model, over its max_pending (models with one).",
        );
        for s in status.models.iter().filter(|s| s.enabled) {
            let limit = live
                .config
                .models
                .get(&s.label)
                .map_or(0, |m| m.max_pending);
            if limit > 0 {
                let v = s.admitted as f64 / f64::from(limit);
                out.sample("apollo_model_utilization", &[("model", &s.label)], v);
            }
        }

        let models: Vec<(String, Arc<ModelMetrics>)> = self
            .counters
            .models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let per_model =
            |out: &mut Writer, name: &str, help: &str, f: &dyn Fn(&ModelMetrics) -> u64| {
                out.family(name, "counter", help);
                for (model, mm) in &models {
                    out.sample(name, &[("model", model)], f(mm) as f64);
                }
            };
        per_model(
            out,
            "apollo_model_inferences_total",
            "Images (and video frames) classified.",
            &|mm| mm.inferences.load(Ordering::Relaxed),
        );
        per_model(
            out,
            "apollo_model_failures_total",
            "Images whose forward pass failed.",
            &|mm| mm.failures.load(Ordering::Relaxed),
        );
        per_model(
            out,
            "apollo_model_loads_total",
            "Times the model's weights were loaded.",
            &|mm| mm.loads.load(Ordering::Relaxed),
        );
        per_model(out, "apollo_scans_total", "Video scans finished.", &|mm| {
            mm.scans.load(Ordering::Relaxed)
        });
        per_model(
            out,
            "apollo_scan_frames_total",
            "Video frames classified by scans.",
            &|mm| mm.scan_frames.load(Ordering::Relaxed),
        );
        per_model(
            out,
            "apollo_scan_early_exits_total",
            "Video scans that stopped early on a trigger.",
            &|mm| mm.scan_early_exits.load(Ordering::Relaxed),
        );
        let hist = |pick: fn(&ModelMetrics) -> &Histogram| -> Vec<(&str, &Histogram)> {
            models
                .iter()
                .map(|(name, mm)| (name.as_str(), pick(mm)))
                .collect()
        };
        out.histogram(
            "apollo_model_batch_size",
            "Images per forward pass.",
            &hist(|mm| &mm.batch_size),
        );
        out.histogram(
            "apollo_model_batch_seconds",
            "Duration of a forward pass.",
            &hist(|mm| &mm.batch_seconds),
        );
        out.histogram(
            "apollo_model_load_seconds",
            "Duration of a weight load, including download and warm-up.",
            &hist(|mm| &mm.load_seconds),
        );
    }

    /// The configured judges: their states, tasks and outcomes. The reason of an
    /// unavailable one is left out: it is free text.
    fn judge_metrics(out: &mut Writer, status: &EngineStatus) {
        out.family(
            "apollo_judge_state",
            "gauge",
            "1 for the state the judge is in: ready, loading or unavailable.",
        );
        for judge in &status.judges {
            for state in JudgeState::NAMES {
                let v = if state == judge.state.name() {
                    1.0
                } else {
                    0.0
                };
                let labels = [("judge", judge.name.as_str()), ("state", state)];
                out.sample("apollo_judge_state", &labels, v);
            }
        }
        for (name, kind, help, value) in JUDGE_FIGURES {
            out.family(name, kind, help);
            for judge in &status.judges {
                out.sample(name, &[("judge", &judge.name)], value(judge) as f64);
            }
        }
        out.family(
            "apollo_judgements_total",
            "counter",
            "Judge tasks this instance finished, by outcome (done, failed, cancelled).",
        );
        for judge in &status.judges {
            for (outcome, n) in [
                ("done", judge.done),
                ("failed", judge.failed),
                ("cancelled", judge.cancelled),
            ] {
                let labels = [("judge", judge.name.as_str()), ("outcome", outcome)];
                out.sample("apollo_judgements_total", &labels, n as f64);
            }
        }
    }

    /// Each memory budget's limit, footprint and Metal part.
    fn budget_metrics(out: &mut Writer, status: &EngineStatus) {
        for (name, help, value) in BUDGET_GAUGES {
            out.family(name, "gauge", help);
            for budget in &status.budgets {
                if let Some(bytes) = value(budget) {
                    out.sample(name, &[("budget", &budget.name)], bytes as f64);
                }
            }
        }
    }

    /// Gauges for the configured blocklists, counters for every list seen since
    /// start.
    fn blocklist_metrics(&self, out: &mut Writer, live: &Live, blocklists: &Blocklists) {
        // Touching each configured list's counters gives it its series from
        // the start, at 0.
        let copies: Vec<_> = live
            .config
            .configured_lists()
            .into_keys()
            .map(|name| {
                self.counters.blocklist(&name);
                let copy = blocklists.handle(&name).copy();
                (name, copy)
            })
            .collect();
        out.family(
            "apollo_blocklist_applied_version",
            "gauge",
            "The version of this instance's copy of the blocklist (absent until it loads).",
        );
        for (list, copy) in &copies {
            if let Some(copy) = copy {
                out.sample(
                    "apollo_blocklist_applied_version",
                    &[("list", list)],
                    copy.version() as f64,
                );
            }
        }
        out.family(
            "apollo_blocklist_entries",
            "gauge",
            "Entries in this instance's copy of the blocklist.",
        );
        for (list, copy) in &copies {
            let v = copy.as_ref().map_or(0, |c| c.len()) as f64;
            out.sample("apollo_blocklist_entries", &[("list", list)], v);
        }
        let counted: Vec<(String, Arc<ListMetrics>)> = self
            .counters
            .blocklists
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        for (name, help, f) in [
            (
                "apollo_blocklist_sync_failures_total",
                "Blocklist syncs with the database that failed (the copy stayed as it was).",
                (|lm: &ListMetrics| lm.sync_failures.load(Ordering::Relaxed))
                    as fn(&ListMetrics) -> u64,
            ),
            (
                "apollo_blocklist_unknown_category_total",
                "Blocklist entries loaded with a category no model here names.",
                |lm: &ListMetrics| lm.unknown_categories.load(Ordering::Relaxed),
            ),
        ] {
            out.family(name, "counter", help);
            for (list, lm) in &counted {
                out.sample(name, &[("list", list)], f(lm) as f64);
            }
        }
    }
}
