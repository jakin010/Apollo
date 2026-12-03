use serde::{Deserialize, Serialize};

use crate::values::Secret;

/// `[webhook]` — outbound delivery target. Omit the section, or set `enabled =
/// false`, to disable.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookConfig {
    /// Send webhooks. `false` turns delivery off but keeps the settings, like
    /// leaving the section out: nothing is sent, nor kept to send later.
    #[serde(default = "crate::config::defaults::enabled")]
    pub enabled: bool,
    /// gRPC target; scheme selects TLS (`https`) vs plaintext (`http`). Any path
    /// component is ignored — the gRPC method path is fixed by the service.
    pub url: String,
    /// Optional shared secret. When set, each delivery carries an
    /// `x-apollo-webhook-signature` metadata header: lowercase-hex HMAC-SHA256 of
    /// the task id, letting the receiver verify the call came from this server.
    #[serde(default)]
    pub secret: Option<Secret>,
    /// How often (seconds) the background loop retries deliveries left pending by
    /// a failure. `0` disables periodic redelivery (still retried on restart).
    #[serde(default = "crate::config::defaults::redelivery_secs")]
    pub redelivery_secs: u32,
}
