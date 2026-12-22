use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How often a run waiting for its slot checks for a cancel.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The `[app].max_concurrent` run slots: at most that many of this node's
/// tasks run at once, whatever their models; the others wait for a slot in
/// the order they asked.
pub(crate) struct RunSlots {
    semaphore: Arc<Semaphore>,
    total: usize,
    waiting: AtomicUsize,
}

impl RunSlots {
    pub(crate) fn new(max_concurrent: u32) -> Self {
        let total = (max_concurrent.max(1) as usize).min(Semaphore::MAX_PERMITS);
        Self {
            semaphore: Arc::new(Semaphore::new(total)),
            total,
            waiting: AtomicUsize::new(0),
        }
    }

    /// As many slots as there can be: every run starts at once.
    pub(crate) fn unlimited() -> Self {
        Self::new(u32::MAX)
    }

    /// A slot, held until the permit drops; `None` once `cancel` fires
    /// first.
    pub(crate) async fn acquire(&self, cancel: &CancelToken) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = Arc::clone(&self.semaphore).try_acquire_owned() {
            return Some(permit);
        }
        let _waiting = Waiting::new(&self.waiting);
        let acquire = Arc::clone(&self.semaphore).acquire_owned();
        tokio::pin!(acquire);
        let mut poll = tokio::time::interval(CANCEL_POLL);
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            tokio::select! {
                biased;
                // The semaphore is never closed.
                permit = &mut acquire => return permit.ok(),
                _ = poll.tick() => {}
            }
        }
    }

    /// `(total, busy, waiting)`: all the slots, those held, and the runs
    /// waiting for one.
    pub(crate) fn snapshot(&self) -> (usize, usize, usize) {
        let busy = self.total - self.semaphore.available_permits();
        (self.total, busy, self.waiting.load(Ordering::SeqCst))
    }
}

/// Counts a run among those waiting for a slot while it lives.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_run_past_the_slots_waits_counted_until_one_is_given_back() {
        let slots = Arc::new(RunSlots::new(1));
        let cancel = CancelToken::new();
        let first = slots.acquire(&cancel).await.unwrap();
        assert_eq!(slots.snapshot(), (1, 1, 0));

        let waiter = {
            let slots = Arc::clone(&slots);
            tokio::spawn(async move { slots.acquire(&CancelToken::new()).await.is_some() })
        };
        while slots.snapshot() != (1, 1, 1) {
            tokio::task::yield_now().await;
        }
        drop(first);
        assert!(waiter.await.unwrap());
        assert_eq!(slots.snapshot(), (1, 0, 0));
    }

    #[tokio::test]
    async fn a_cancel_ends_the_wait_for_a_slot_and_leaves_the_slot_free() {
        let slots = Arc::new(RunSlots::new(1));
        let held = slots.acquire(&CancelToken::new()).await.unwrap();
        let cancel = CancelToken::new();
        let waiter = {
            let (slots, cancel) = (Arc::clone(&slots), cancel.clone());
            tokio::spawn(async move { slots.acquire(&cancel).await.is_none() })
        };
        while slots.snapshot() != (1, 1, 1) {
            tokio::task::yield_now().await;
        }
        cancel.cancel();
        assert!(waiter.await.unwrap());
        assert_eq!(slots.snapshot(), (1, 1, 0));
        drop(held);
        assert_eq!(slots.snapshot(), (1, 0, 0));
    }
}
