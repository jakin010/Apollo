use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use apollo_domain::place::Place;

use super::histogram::SECONDS;
use super::{CounterVec, Histogram, ListMetrics, ModelMetrics};
use crate::Overload;
use crate::dto::PlaceStatus;

/// Everything the engine counts.
pub(crate) struct Metrics {
    /// By outcome: `accepted`, `existing`, `invalid`, `overloaded`, `error`.
    pub(crate) submissions: CounterVec,
    /// Overloaded submissions, by the limit that refused them: `queue`,
    /// `memory`, `bulk`, `judge`.
    pub(crate) overloaded: CounterVec,
    /// Tasks this instance failed for their end time, by the place they waited or
    /// ran at.
    pub(crate) expired: CounterVec,
    /// Bytes fetched for remote and local-file inputs (not uploads).
    pub(crate) fetch_bytes: AtomicU64,
    pub(crate) fetch_seconds: Histogram,
    /// By kind: `transient` (retried) or `permanent`.
    pub(crate) fetch_failures: CounterVec,
    /// Model results served from the result cache.
    pub(crate) cache_hits: AtomicU64,
    /// By event (`progress`, `finished`) and result (`ok`, `error`).
    pub(crate) webhook_deliveries: CounterVec,
    pub(crate) models: Mutex<BTreeMap<String, Arc<ModelMetrics>>>,
    /// Per blocklist, by name (a [`CounterVec`] only takes static labels).
    pub(crate) blocklists: Mutex<BTreeMap<String, Arc<ListMetrics>>>,
}

impl Metrics {
    pub(crate) fn new() -> Self {
        let expired = CounterVec::default();
        // An alarm needs the series before the first one expires.
        for place in PlaceStatus::ALWAYS {
            expired.touch(&[place]);
        }
        Self {
            submissions: CounterVec::default(),
            overloaded: CounterVec::default(),
            expired,
            fetch_bytes: AtomicU64::new(0),
            fetch_seconds: Histogram::new(SECONDS),
            fetch_failures: CounterVec::default(),
            cache_hits: AtomicU64::new(0),
            webhook_deliveries: CounterVec::default(),
            models: Mutex::new(BTreeMap::new()),
            blocklists: Mutex::new(BTreeMap::new()),
        }
    }

    /// The metrics of model `name`, created on first use.
    pub(crate) fn model(&self, name: &str) -> Arc<ModelMetrics> {
        Arc::clone(
            self.models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(name.to_string())
                .or_insert_with(|| Arc::new(ModelMetrics::new())),
        )
    }

    /// The metrics of blocklist `name`, created on first use.
    pub(crate) fn blocklist(&self, name: &str) -> Arc<ListMetrics> {
        Arc::clone(
            self.blocklists
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(name.to_string())
                .or_default(),
        )
    }

    pub(crate) fn submission(&self, outcome: &'static str) {
        self.submissions.inc(&[outcome]);
    }

    pub(crate) fn overloaded(&self, reason: Overload) {
        self.overloaded.inc(&[reason.as_str()]);
    }

    pub(crate) fn expired(&self, place: &Place) {
        self.expired.inc(&[PlaceStatus::name_of(place)]);
    }

    pub(crate) fn fetch_failed(&self, transient: bool) {
        self.fetch_failures
            .inc(&[if transient { "transient" } else { "permanent" }]);
    }

    pub(crate) fn webhook(&self, event: &'static str, ok: bool) {
        self.webhook_deliveries
            .inc(&[event, if ok { "ok" } else { "error" }]);
    }
}
