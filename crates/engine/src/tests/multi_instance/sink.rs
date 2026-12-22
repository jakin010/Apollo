use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{Call, Holds, Log};
use crate::dto::EventKind;
use crate::testing::recorder::{RECORDER_TARGET, Recorder};
use crate::webhook::dto::TaskEvent;
use crate::webhook::{WebhookError, WebhookSink};

/// The webhooks an instance sends.
#[derive(Clone, Copy)]
pub(super) enum SinkKind {
    /// To the fleet's receiver.
    Fleet,
    /// To the fleet's receiver, which refuses this instance's first
    /// FINISHED sends; PROGRESS sends, which come when a run is slow, go
    /// through and use none of them.
    Refusing(u32),
    /// To a receiver of its own, at this target.
    Target(&'static str),
    /// None: webhooks are off.
    Off,
}

/// An instance's webhook receiver: the new recording sink, logging each
/// event it takes in the fleet's log. A send can be held before it reaches
/// the receiver, by the instance's holds.
pub(super) struct Sink {
    pub(super) who: &'static str,
    pub(super) log: Arc<Log>,
    pub(super) holds: Arc<Holds>,
    recorder: Recorder,
    target: &'static str,
    /// FINISHED sends left to refuse.
    refusals: AtomicU32,
}

impl Sink {
    /// The sink `kind` names; `None` for [`SinkKind::Off`].
    pub(super) fn new(
        who: &'static str, log: Arc<Log>, holds: Arc<Holds>, kind: SinkKind,
    ) -> Option<Self> {
        let (target, refusals) = match kind {
            SinkKind::Fleet => (RECORDER_TARGET, 0),
            SinkKind::Refusing(sends) => (RECORDER_TARGET, sends),
            SinkKind::Target(target) => (target, 0),
            SinkKind::Off => return None,
        };
        Some(Self {
            who,
            log,
            holds,
            recorder: Recorder::default(),
            target,
            refusals: AtomicU32::new(refusals),
        })
    }
}

#[async_trait::async_trait]
impl WebhookSink for Sink {
    async fn deliver(&self, event: &TaskEvent) -> Result<(), WebhookError> {
        let call = Call::Webhook(event.task.id.clone(), event.kind, event.task.state);
        self.holds.pass(&call).await;
        let refused = event.kind == EventKind::Finished
            && self
                .refusals
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
        if refused {
            return Err(WebhookError("the receiver refuses this send".into()));
        }
        self.recorder.deliver(event).await?;
        self.log.push(self.who, call);
        Ok(())
    }

    fn target(&self) -> String {
        self.target.to_string()
    }
}
