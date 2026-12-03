//! Outbound webhook delivery.
//!
//! The engine decides *when* to fire — a progress event each time the task moves
//! on (processing, retrying), and a finished event once it is completed, failed
//! or cancelled — and tracks a delivered flag for finished events so they
//! survive restarts; the *how* (converting to the wire format and making the
//! gRPC call) is injected as a [`WebhookSink`](crate::WebhookSink) by the
//! server/app layer, so this crate stays free of the protobuf types.

mod deliver;
mod delivering;
mod push;
mod redeliver;
mod webhook_sink;

pub(crate) use delivering::Delivering;
pub(super) use redeliver::MAX_DELIVERING;
pub use webhook_sink::{WebhookError, WebhookSink};
