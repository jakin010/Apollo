use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_client::{
    Ack, Task, TaskEvent, TaskEventType, TaskKind, WebhookHandler, WebhookReceiver,
};
use tonic::transport::server::TcpIncoming;
use tonic::{Response, Status};

/// A webhook receiver that refuses the first FINISHED event of a judge's task, and keeps
/// every event sent to it, that one too.
#[derive(Clone, Default)]
pub(crate) struct Receiver {
    events: Arc<Mutex<Vec<TaskEvent>>>,
    refused: Arc<AtomicBool>,
}

impl Receiver {
    /// The receiver, serving until the process ends, and its URL.
    pub(crate) fn start() -> (Self, String) {
        let receiver = Self::default();
        let listener = TcpIncoming::bind(([127, 0, 0, 1], 0).into()).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = WebhookReceiver::new(receiver.clone());
        tokio::spawn(served.serve_on(listener, std::future::pending()));
        (receiver, url)
    }

    pub(crate) fn events(&self) -> Vec<TaskEvent> {
        self.events.lock().unwrap().clone()
    }

    /// Returns once `count` FINISHED events were sent for the task `id`.
    pub(crate) async fn wait_for_finished(&self, id: &str, count: usize) {
        let is_finished = |event: &&TaskEvent| {
            let task = event.task.as_ref();
            event.r#type() == TaskEventType::Finished && task.is_some_and(|t| t.id == id)
        };
        for _ in 0..1000 {
            if self.events().iter().filter(is_finished).count() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the task {id} had no {count} webhooks");
    }
}

#[tonic::async_trait]
impl WebhookHandler for Receiver {
    async fn on_event(&self, event: TaskEvent) -> Result<Response<Ack>, Status> {
        let judge = event.r#type() == TaskEventType::Finished
            && event.task.as_ref().map(Task::kind) == Some(TaskKind::Judge);
        self.events.lock().unwrap().push(event);
        if judge && !self.refused.swap(true, Ordering::SeqCst) {
            return Err(Status::unavailable("the receiver is starting"));
        }
        Ok(Response::new(Ack {}))
    }
}
