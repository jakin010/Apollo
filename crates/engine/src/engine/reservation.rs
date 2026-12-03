//! [`Reservation`]: an accepted item's share of the admission counters.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::Inner;

/// One accepted, unfinished item's share of the admission counters: one unit
/// of `in_flight` and one per model it runs. Given back on drop, so every way
/// an item ends (finished, failed, cancelled, panicked, or a submission whose
/// task could not be stored) releases it exactly once.
pub(crate) struct Reservation {
    pub(super) inner: Arc<Inner>,
    pub(super) models: Vec<String>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.inner.in_flight.fetch_sub(1, Ordering::SeqCst);
        let mut admitted = self
            .inner
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for label in &self.models {
            if let Some(n) = admitted.get_mut(label) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    admitted.remove(label);
                }
            }
        }
    }
}
