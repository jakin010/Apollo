//! The new engine's webhooks: FINISHED events delivered from the outbox, and
//! PROGRESS events pushed best-effort as a task moves on.
//!
//! The engine decides when an event goes out; how it reaches the receiver
//! (the wire format and the gRPC call) is the [`WebhookSink`] the server
//! injects, so this crate stays free of the protobuf types. A task's one
//! FINISHED event is written with its finish
//! ([`TaskStore::finish_task`](apollo_storage::store::TaskStore::finish_task));
//! [`OutboxDelivery`] sends it under a delivery claim, which it renews while
//! sending, and retries it until it is delivered.

mod delivering;
// The engine handle runs them; until then only their tests do.
#[cfg_attr(not(any(test, feature = "test-util")), expect(dead_code))]
mod deliver;
pub mod dto;
#[cfg_attr(not(any(test, feature = "test-util")), expect(dead_code))]
mod outbox_delivery;
#[cfg_attr(not(any(test, feature = "test-util")), expect(dead_code))]
mod progress_push;
#[cfg_attr(not(test), expect(dead_code))]
mod redeliver;
mod webhook_sink;

#[cfg(test)]
mod tests;

pub(crate) use outbox_delivery::OutboxDelivery;
#[cfg_attr(not(any(test, feature = "test-util")), expect(unused_imports))]
pub(crate) use progress_push::ProgressPush;
pub use webhook_sink::{WebhookError, WebhookSink};
