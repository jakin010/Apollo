//! Waiting for a slot, a backoff or a download, which a cancel ends at once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::Engine;
use crate::priority_gate::GatePermit;

impl Engine {
    /// A gate slot at `priority`, or `None` once `cancel` is set (checked again
    /// on every cancel, so a waiting item doesn't wait for a slot to find out).
    pub(crate) async fn slot_or_cancel(
        &self, priority: i32, cancel: &AtomicBool,
    ) -> Option<GatePermit> {
        // Dropped by a cancel, the wait gives back a slot handed over.
        let slot = self.inner.gate.clone().acquire(priority);
        self.unless_cancelled(slot, cancel).await
    }

    /// `fut`'s output, or `None` (with `fut` dropped) once `cancel` is set,
    /// which is checked again on every cancel.
    pub(super) async fn unless_cancelled<T>(
        &self, fut: impl Future<Output = T>, cancel: &AtomicBool,
    ) -> Option<T> {
        let mut fut = Box::pin(fut);
        loop {
            // Registered before the check, so a cancel between the two still
            // wakes this wait.
            let notified = self.inner.cancelled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if cancel.load(Ordering::SeqCst) {
                return None;
            }
            tokio::select! {
                // Both can land together; the cancel wins.
                out = &mut fut => return (!cancel.load(Ordering::SeqCst)).then_some(out),
                () = &mut notified => {}
            }
        }
    }

    /// Sleep for `duration`, or less if `cancel` is set meanwhile. Returns
    /// whether the item was cancelled.
    pub(crate) async fn sleep_or_cancel(&self, duration: Duration, cancel: &AtomicBool) -> bool {
        let sleep = tokio::time::sleep(duration);
        self.unless_cancelled(sleep, cancel).await.is_none()
    }
}
