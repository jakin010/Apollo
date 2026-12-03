use serde::{Deserialize, Serialize};

use crate::config::defaults;
use crate::sections::AppConfig;

/// `[health]` — HTTP health checks for load balancers and orchestrators
/// (`/livez`, `/readyz`, `/readyz/strict`, `/load`) on their own plaintext
/// listener, separate from the gRPC port, and optionally a HAProxy agent.
/// Off by default. Every field but `degraded_at` needs a restart.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HealthConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Bind host/IP. Unset binds where `[app].endpoint` does.
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default = "crate::config::defaults::health_port")]
    pub port: u16,
    /// IPs and CIDRs of the peers that may connect. Unset admits anyone who
    /// can reach the port; see [`HealthConfig::allowlist`].
    #[serde(default)]
    pub allow: Option<Vec<String>>,
    /// Port of the HAProxy agent (`agent-check`), on `endpoint`, for the
    /// peers `allow` admits. 0 (the default) is off.
    #[serde(default)]
    pub agent_port: u16,
    /// Utilization (0 to 1) at which the instance reports itself degraded
    /// for load, above 0 and at most 1. Applies on reload.
    #[serde(default = "crate::config::defaults::degraded_at")]
    pub degraded_at: f64,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            port: defaults::health_port(),
            allow: None,
            agent_port: 0,
            degraded_at: defaults::degraded_at(),
        }
    }
}

impl HealthConfig {
    /// The host it binds: `endpoint`, or `app`'s when unset.
    pub fn bind_host<'a>(&'a self, app: &'a AppConfig) -> &'a str {
        self.endpoint.as_deref().unwrap_or(&app.endpoint)
    }

    /// `allow` parsed; see [`Allowlist::parse_field`](crate::Allowlist::parse_field).
    pub fn allowlist(&self) -> Result<Option<crate::Allowlist>, Vec<String>> {
        crate::Allowlist::parse_field(self.allow.as_deref())
    }
}
