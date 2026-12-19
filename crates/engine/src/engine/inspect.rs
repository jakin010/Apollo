//! What the tests read from an [`Engine`], and the uploads they stage for one.

use std::path::PathBuf;

use crate::Engine;

impl Engine {
    /// Items accepted or resumed and not finished.
    pub(crate) fn in_flight(&self) -> usize {
        self.inner
            .in_flight
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the run of `id` has lost its claim, or stopped for want of a
    /// renewal; `None` when there is none.
    pub(crate) fn run_lost(&self, id: &str) -> Option<bool> {
        self.inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|r| r.lost())
    }

    pub(crate) fn cache_hits(&self) -> u64 {
        self.inner
            .metrics
            .cache_hits
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A new upload of `bytes` in this engine's upload directory, as an
    /// inline-bytes `Classify` stages it.
    pub(crate) fn stage(&self, bytes: &[u8]) -> PathBuf {
        let path = self
            .ensure_upload_dir()
            .unwrap()
            .join(format!("{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        path
    }
}
