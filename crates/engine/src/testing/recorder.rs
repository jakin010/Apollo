//! [`Recorder`]: a webhook receiver of the new [`WebhookSink`] that records
//! what it receives.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use apollo_domain::TaskState;

use crate::dto::EventKind;
use crate::webhook::dto::TaskEvent;
use crate::webhook::{WebhookError, WebhookSink};

/// The target every [`Recorder`] delivers to.
pub const RECORDER_TARGET: &str = "test://recorder";

/// Records every event it takes. It can refuse its first sends, and take a
/// while over each.
#[derive(Default)]
pub struct Recorder {
    events: Mutex<Vec<TaskEvent>>,
    failing: AtomicU32,
    attempts: AtomicU32,
    delay: Duration,
}

impl Recorder {
    /// A recorder that refuses its first `sends` sends.
    pub fn failing(sends: u32) -> Self {
        Self {
            failing: AtomicU32::new(sends),
            ..Self::default()
        }
    }

    /// A recorder that takes `delay` over each send.
    pub fn slow(delay: Duration) -> Self {
        Self {
            delay,
            ..Self::default()
        }
    }

    /// Every event taken, in order.
    pub fn events(&self) -> Vec<TaskEvent> {
        self.events.lock().unwrap().clone()
    }

    /// The states of the task's FINISHED events taken.
    pub fn finished(&self, task_id: &str) -> Vec<TaskState> {
        self.of(task_id, EventKind::Finished)
    }

    /// The states of the task's PROGRESS events taken.
    pub fn progress(&self, task_id: &str) -> Vec<TaskState> {
        self.of(task_id, EventKind::Progress)
    }

    /// Every send, refused ones included.
    pub fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::SeqCst)
    }

    fn of(&self, task_id: &str, kind: EventKind) -> Vec<TaskState> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.kind == kind && event.task.id == task_id)
            .map(|event| event.task.state)
            .collect()
    }
}

#[async_trait::async_trait]
impl WebhookSink for Recorder {
    async fn deliver(&self, event: &TaskEvent) -> Result<(), WebhookError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let refused = self
            .failing
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if refused {
            return Err(WebhookError("the recorder refuses this send".into()));
        }
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }

    fn target(&self) -> String {
        RECORDER_TARGET.into()
    }
}
