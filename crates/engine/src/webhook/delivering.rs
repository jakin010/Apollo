use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

use apollo_storage::dto::PendingEvent;

use super::outbox_delivery::Shared;

/// An event this instance is delivering, registered with its
/// [`OutboxDelivery`](super::OutboxDelivery) until dropped, so its claim is
/// renewed meanwhile.
pub(super) struct Delivering {
    shared: Arc<Shared>,
    pub(super) event: PendingEvent,
    lost: Arc<AtomicBool>,
}

impl Delivering {
    /// Registers the delivery of `event`; `None` if this instance is
    /// delivering it already.
    pub(super) fn start(shared: &Arc<Shared>, event: PendingEvent) -> Option<Self> {
        let lost = Arc::new(AtomicBool::new(false));
        let mut delivering = shared
            .delivering
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Already being delivered here: a round that claimed it meanwhile
        // leaves it to that delivery rather than sending it twice.
        if delivering.contains_key(&event.task_id) {
            return None;
        }
        delivering.insert(event.task_id.clone(), (event.clone(), lost.clone()));
        Some(Self {
            shared: shared.clone(),
            event,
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
        let mut delivering = self
            .shared
            .delivering
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if delivering
            .get(&self.event.task_id)
            .is_some_and(|(_, lost)| Arc::ptr_eq(lost, &self.lost))
        {
            delivering.remove(&self.event.task_id);
        }
    }
}
