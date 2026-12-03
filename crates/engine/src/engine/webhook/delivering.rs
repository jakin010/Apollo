use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::Inner;

/// A delivery this process is making, in [`Inner::deliveries`] until dropped.
pub(crate) struct Delivering {
    inner: Arc<Inner>,
    pub(super) key: (String, usize),
    lost: Arc<AtomicBool>,
}

impl Delivering {
    /// Register the delivery of `task_id`'s item; `None` if this process is
    /// delivering it already.
    pub(super) fn start(inner: &Arc<Inner>, task_id: &str, item_index: usize) -> Option<Self> {
        let key = (task_id.to_string(), item_index);
        let lost = Arc::new(AtomicBool::new(false));
        let mut deliveries = inner
            .deliveries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Already being delivered here (a claim taken meanwhile waits for its
        // claim to lapse, a delay rather than a second send).
        if deliveries.contains_key(&key) {
            return None;
        }
        deliveries.insert(key.clone(), lost.clone());
        Some(Self {
            inner: inner.clone(),
            key,
            lost,
        })
    }

    /// Another instance has taken the delivery claim over.
    pub(super) fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }
}

impl Drop for Delivering {
    fn drop(&mut self) {
        let mut deliveries = self
            .inner
            .deliveries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if deliveries
            .get(&self.key)
            .is_some_and(|lost| Arc::ptr_eq(lost, &self.lost))
        {
            deliveries.remove(&self.key);
        }
    }
}
