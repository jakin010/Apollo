use std::sync::atomic::{AtomicU64, Ordering};

/// One list's counters, kept by name across reloads.
#[derive(Default)]
pub(crate) struct ListMetrics {
    pub(crate) sync_failures: AtomicU64,
    pub(crate) unknown_categories: AtomicU64,
}

impl ListMetrics {
    pub(crate) fn sync_failed(&self) {
        self.sync_failures.fetch_add(1, Ordering::Relaxed);
    }
}
