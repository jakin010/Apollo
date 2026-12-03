use std::sync::Mutex;

use apollo_domain::TaskState;

/// A webhook receiver that records each event: its kind, task and task state.
#[derive(Default)]
pub(crate) struct Recorder(pub(crate) Mutex<Vec<(crate::EventKind, String, TaskState)>>);

impl Recorder {
    pub(crate) fn finished(&self, task_id: &str) -> Vec<TaskState> {
        let events = self.0.lock().unwrap();
        events
            .iter()
            .filter(|(kind, id, _)| *kind == crate::EventKind::Finished && id == task_id)
            .map(|(_, _, state)| *state)
            .collect()
    }
}

#[async_trait::async_trait]
impl crate::WebhookSink for Recorder {
    async fn deliver(&self, event: &crate::TaskEvent) -> Result<(), crate::WebhookError> {
        let mut events = self.0.lock().unwrap();
        events.push((event.kind, event.task.id.clone(), event.task.state));
        Ok(())
    }

    fn target(&self) -> String {
        "test://recorder".into()
    }
}
