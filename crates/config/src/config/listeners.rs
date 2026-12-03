//! Which listeners a config runs, and whether they clash.

use std::net::IpAddr;

use apollo_domain::IpAddrExt;

use super::Config;

impl Config {
    /// The listeners that run, each as its port's field, its host as
    /// written and its port: the gRPC port, then the health port and the
    /// agent port, then the metrics port.
    pub fn listeners(&self) -> Vec<(&'static str, &str, u16)> {
        let mut listeners = vec![("app.port", self.app.endpoint.as_str(), self.app.port)];
        if self.health.enabled {
            let host = self.health.bind_host(&self.app);
            listeners.push(("health.port", host, self.health.port));
            // 0 is off.
            if self.health.agent_port != 0 {
                listeners.push(("health.agent_port", host, self.health.agent_port));
            }
        }
        if self.metrics.enabled {
            let host = self.metrics.endpoint.as_str();
            listeners.push(("metrics.port", host, self.metrics.port));
        }
        listeners
    }

    /// The listeners that run: no port 0, and each its own port where their
    /// hosts, as written, overlap. A hostname that names another listener's
    /// IP is caught at start, once it resolves.
    pub(super) fn check_listeners(&self, errs: &mut Vec<String>) {
        let listeners = self.listeners();
        for (i, &(field, host, port)) in listeners.iter().enumerate() {
            if port == 0 {
                errs.push(format!("{field} must not be 0"));
                continue;
            }
            for &(other, other_host, other_port) in &listeners[..i] {
                if port == other_port && hosts_overlap(host, other_host) {
                    errs.push(format!(
                        "{field} {port} is also {other}: give each listener its own port"
                    ));
                }
            }
        }
    }
}

/// Whether listeners bound to hosts `a` and `b` can clash on one port: the
/// same host, or a wildcard address that takes the other's connections too.
fn hosts_overlap(a: &str, b: &str) -> bool {
    match (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
        (Ok(a), Ok(b)) => a.overlaps(b),
        (Ok(ip), Err(_)) | (Err(_), Ok(ip)) => ip.is_unspecified(),
        (Err(_), Err(_)) => a.eq_ignore_ascii_case(b),
    }
}
