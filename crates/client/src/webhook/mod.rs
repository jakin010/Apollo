//! The `Webhook` receiver: serve this to get task results pushed to you.
//!
//! If you set a shared secret (the same value as the apollo server's
//! `[webhook].secret`), every delivery's signature is verified for you against
//! the raw request bytes before your handler runs: a missing, invalid, or stale
//! (replayed) signature is rejected with `unauthenticated`. See
//! [`webhook_signature`](crate::webhook_signature) for the scheme, e.g. to verify
//! deliveries in a receiver you build yourself.

mod signature;
mod verified;
mod webhook_handler;
mod webhook_receiver;

#[cfg(test)]
mod tests;

pub use webhook_handler::WebhookHandler;
pub use webhook_receiver::{WebhookReceiver, serve_webhook, serve_webhook_with_shutdown};
