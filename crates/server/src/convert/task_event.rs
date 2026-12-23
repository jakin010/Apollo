use apollo_engine::EventKind;
use apollo_engine::webhook::dto::TaskEvent;
use apollo_proto as pb;

use super::View;
use super::task::task_to_proto;

/// A webhook event as `Webhook.Notify` sends it at `sent_at` (unix seconds):
/// the task in the `DEFAULT` view, its `metadata` included, and the
/// `passthrough`, which no other reply shows.
pub(crate) fn task_event_to_proto(event: &TaskEvent, sent_at: i64) -> pb::TaskEvent {
    let kind = match event.kind {
        EventKind::Progress => pb::TaskEventType::Progress,
        EventKind::Finished => pb::TaskEventType::Finished,
    };
    pb::TaskEvent {
        r#type: kind as i32,
        task: Some(task_to_proto(event.task.clone(), View::Default, 0)),
        attempt: event.attempt,
        sent_at: Some(pb::Timestamp {
            seconds: sent_at,
            nanos: 0,
        }),
        passthrough: event.passthrough.clone(),
    }
}
