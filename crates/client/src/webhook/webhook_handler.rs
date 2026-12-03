use std::sync::Arc;

use tonic::{Request, Response, Status};

use apollo_proto::webhook_server::Webhook;
use apollo_proto::{Ack, TaskEvent};

/// Handle task events. A `FINISHED` [`TaskEvent`] arrives once a task is
/// completed, failed or cancelled, and best-effort `PROGRESS` events on the way
/// (processing, retrying); each carries the task as it is then. Finished events
/// are delivered at least once, so dedupe (e.g. by `task.id`).
///
/// Return `Ok(Response::new(Ack {}))` to acknowledge the delivery; returning an
/// error `Status` tells the sender the delivery was not accepted, so it will be
/// retried on the next redelivery pass.
///
/// Implement with `#[tonic::async_trait]` (re-exported as
/// [`apollo_client::async_trait`](crate::async_trait)).
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[tonic::async_trait]
pub trait WebhookHandler: Send + Sync + 'static {
    async fn on_event(&self, event: TaskEvent) -> Result<Response<Ack>, Status>;
}

/// Adapts a [`WebhookHandler`] to the generated `Webhook` service.
pub(super) struct Handler<H> {
    handler: Arc<H>,
}

impl<H> Handler<H> {
    pub(super) fn new(handler: H) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }
}

#[tonic::async_trait]
impl<H: WebhookHandler> Webhook for Handler<H> {
    async fn notify(&self, request: Request<TaskEvent>) -> Result<Response<Ack>, Status> {
        self.handler.on_event(request.into_inner()).await
    }
}
