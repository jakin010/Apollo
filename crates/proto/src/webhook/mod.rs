//! What a webhook delivery carries besides its message.

mod webhook_secret;
pub mod webhook_signature;

pub use webhook_secret::{EmptySecret, WebhookSecret};
