//! The metrics in the Prometheus text format.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_domain::SystemTimeExt;

use crate::dto::EngineStatus;
use crate::live::Live;
use crate::metrics::{Histogram, ListMetrics, ModelMetrics, Writer};
use crate::{DEGRADED, Database, Engine, Phase};

impl Engine {
    /// Count a connection or request that `listener`'s allow list refused
    /// (`apollo_listener_refused_total`).
    pub fn note_refused(&self, listener: &'static str) {
        self.inner.lifecycle.note_refused(listener);
    }

    /// The current metrics in the Prometheus text format. The database
    /// counts wait as long as [`Engine::status`] does; without them,
    /// `apollo_tasks` and `apollo_webhooks_pending` are left out.
    pub async fn metrics_text(&self) -> String {
        self.metrics_within(self.status_limit()).await
    }

    /// [`Engine::metrics_text`], waiting at most `limit` for the database.
    pub(crate) async fn metrics_within(&self, limit: Duration) -> String {
        let status = self.status_within(limit).await;
        let live = self.live();
        let mut out = Writer::default();
        self.instance_metrics(&mut out, &live);
        self.queue_metrics(&mut out, &status);
        self.fetch_metrics(&mut out);
        self.delivery_metrics(&mut out, &status);
        self.model_metrics(&mut out, &status, &live);
        self.blocklist_metrics(&mut out, &status);
        out.0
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

        let lc = &self.inner.lifecycle;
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
            "How close the instance is to refusing work, from 0 to 1 (rises at once, falls over about 5 s).",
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

    /// Submissions, stored tasks, inputs in flight, slots and memory.
    fn queue_metrics(&self, out: &mut Writer, status: &EngineStatus) {
        let m = &self.inner.metrics;
        out.counter_vec(
            "apollo_submissions_total",
            "Submissions, by outcome (accepted, existing, invalid, overloaded, error).",
            &["outcome"],
            &m.submissions,
        );
        out.counter_vec(
            "apollo_submissions_overloaded_total",
            "Overloaded submissions, by the limit that refused them (queue, memory, model).",
            &["reason"],
            &m.overloaded,
        );
        out.counter_vec(
            "apollo_items_finished_total",
            "Inputs that finished, by final state.",
            &["state"],
            &m.items_finished,
        );

        out.gauge(
            "apollo_metrics_database_ok",
            "1 when the database answered this scrape's counts in time (apollo_tasks, apollo_webhooks_pending).",
            if status.stored.is_some() { 1.0 } else { 0.0 },
        );
        if let Some(stored) = &status.stored {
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
            "Inputs accepted and not finished.",
            status.items_in_flight as f64,
        );
        out.gauge(
            "apollo_max_pending",
            "Limit on inputs in flight before submissions are rejected (0 = none).",
            status.max_pending as f64,
        );
        out.gauge(
            "apollo_slots",
            "Inputs that may be processed at once ([app].max_concurrent).",
            status.slots_total as f64,
        );
        out.gauge(
            "apollo_slots_busy",
            "Inputs being processed.",
            status.slots_busy as f64,
        );
        out.gauge(
            "apollo_slots_waiting",
            "Inputs waiting for a slot.",
            status.slots_waiting as f64,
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

    /// Fetches and the result cache.
    fn fetch_metrics(&self, out: &mut Writer) {
        let m = &self.inner.metrics;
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
    fn delivery_metrics(&self, out: &mut Writer, status: &EngineStatus) {
        let m = &self.inner.metrics;
        if let Some(pending) = status.stored.as_ref().and_then(|s| s.webhooks_pending) {
            out.gauge(
                "apollo_webhooks_pending",
                "Finished inputs whose webhook event is not delivered yet.",
                pending as f64,
            );
        }
        out.counter_vec(
            "apollo_webhook_deliveries_total",
            "Webhook delivery attempts, by event and result.",
            &["event", "result"],
            &m.webhook_deliveries,
        );
        out.counter_vec(
            "apollo_listener_refused_total",
            "Connections and requests refused by a listener's allow list, by listener.",
            &["listener"],
            self.inner.lifecycle.refused(),
        );
    }

    /// Gauges for the configured models, counters for every model seen since
    /// start.
    fn model_metrics(&self, out: &mut Writer, status: &EngineStatus, live: &Live) {
        let m = &self.inner.metrics;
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
            "Inputs accepted and not finished that run the model (checked against its max_pending).",
        );
        for s in &status.models {
            let v = s.admitted as f64;
            out.sample("apollo_model_items_admitted", &[("model", &s.label)], v);
        }
        out.family(
            "apollo_model_utilization",
            "gauge",
            "Inputs admitted over the model's max_pending (models with one).",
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

        let models: Vec<(String, Arc<ModelMetrics>)> = m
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

    /// Gauges for the configured blocklists, counters for every list seen since
    /// start.
    fn blocklist_metrics(&self, out: &mut Writer, status: &EngineStatus) {
        let m = &self.inner.metrics;
        out.family(
            "apollo_blocklist_applied_version",
            "gauge",
            "The version of this instance's copy of the blocklist (absent until it loads).",
        );
        for b in &status.blocklists {
            if let Some(v) = b.version {
                out.sample(
                    "apollo_blocklist_applied_version",
                    &[("list", &b.list)],
                    v as f64,
                );
            }
        }
        out.family(
            "apollo_blocklist_entries",
            "gauge",
            "Entries in this instance's copy of the blocklist.",
        );
        for b in &status.blocklists {
            let v = b.entries as f64;
            out.sample("apollo_blocklist_entries", &[("list", &b.list)], v);
        }
        let lists: Vec<(String, Arc<ListMetrics>)> = m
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
            for (list, lm) in &lists {
                out.sample(name, &[("list", list)], f(lm) as f64);
            }
        }
    }
}
