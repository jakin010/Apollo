use serde::{Deserialize, Serialize};

use crate::config::defaults;

/// `[metrics]` — a Prometheus scrape endpoint (`GET /metrics`) on its own
/// listener, separate from the gRPC port. Off by default. `allow` applies on
/// reload; the other fields need a restart.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Bind host/IP. Loopback by default: the metrics are not authenticated.
    #[serde(default = "crate::config::defaults::metrics_endpoint")]
    pub endpoint: String,
    #[serde(default = "crate::config::defaults::metrics_port")]
    pub port: u16,
    /// IPs and CIDRs of the peers that may connect. Unset admits anyone who
    /// can reach the port; see [`MetricsConfig::allowlist`].
    #[serde(default)]
    pub allow: Option<Vec<String>>,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: defaults::metrics_endpoint(),
            port: defaults::metrics_port(),
            allow: None,
        }
    }
}

impl MetricsConfig {
    /// `allow` parsed; see [`Allowlist::parse_field`](crate::Allowlist::parse_field).
    pub fn allowlist(&self) -> Result<Option<crate::Allowlist>, Vec<String>> {
        crate::Allowlist::parse_field(self.allow.as_deref())
    }
}
