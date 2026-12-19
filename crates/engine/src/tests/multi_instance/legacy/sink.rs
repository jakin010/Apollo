use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Call, Holds, Log};
use crate::{EventKind, TaskEvent, WebhookError, WebhookSink};

/// An instance's webhook receiver: logs each event and can hold it.
pub(super) struct Sink {
    pub(super) who: &'static str,
    pub(super) log: Arc<Log>,
    pub(super) holds: Holds,
    /// The receiver it says it delivers to.
    pub(super) target: &'static str,
    /// Fail this many more finished-event deliveries (not logged as
    /// received).
    pub(super) fail: AtomicUsize,
}

#[async_trait::async_trait]
impl WebhookSink for Sink {
    async fn deliver(&self, event: &TaskEvent) -> Result<(), WebhookError> {
        let call = Call::Webhook(event.task.id.clone(), event.kind, event.task.state);
        self.holds.pass(&call).await;
        if event.kind == EventKind::Finished
            && self
                .fail
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
        {
            return Err(WebhookError("the receiver refused it".into()));
        }
        self.log.push(self.who, call);
        Ok(())
    }

    fn target(&self) -> String {
        self.target.into()
    }
}

/// Which webhook sink an instance gets.
#[derive(Clone, Copy)]
pub(super) enum SinkKind {
    /// The fleet's ([`FLEET_TARGET`]).
    Fleet,
    /// One that says it delivers to another receiver.
    Target(&'static str),
    /// None: webhooks off.
    Off,
}

/// The receiver every instance's sink delivers to, unless a test says
/// otherwise: the same for all, whatever their `[webhook]` url.
pub(super) const FLEET_TARGET: &str = "test://fleet";
