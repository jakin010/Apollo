use std::net::Ipv6Addr;
use std::time::Duration;

use apollo_domain::place::{Place, ServerName};

use super::Room;
use crate::error::{Result, StorageError};

/// What a machine says about itself, one row per name. Every server on the
/// database reads it, so no field may hold a key, a token or a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// A main's node id, or the name in a helper's key.
    pub name: String,
    pub kind: NodeKind,
    /// A main's process, new at each of its starts; a helper's session, new
    /// each time it joins.
    pub process: String,
    pub room: Option<Room>,
    pub version: Option<String>,
    pub settings_hash: Option<String>,
    /// Where helpers reach a main: `host:port`.
    pub address: Option<String>,
    /// The enabled models and the judges a main knows, as JSON.
    pub models_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Main,
    Helper { place: ServerName },
}

impl Node {
    /// A machine not seen for longer than this is gone.
    pub const GONE_AFTER: Duration = Duration::from_secs(5 * 60);

    /// How long the row of a machine that isn't seen any more is kept.
    pub(crate) const KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);

    /// Refuses an address that isn't `host:port`: a URL can carry a login or a
    /// token. The error doesn't repeat it.
    pub(crate) fn check(&self) -> Result<()> {
        if self.address.as_deref().is_none_or(is_host_and_port) {
            return Ok(());
        }
        Err(StorageError::Invalid(format!(
            "the address of `{}` is not `host:port`",
            self.name
        )))
    }

    /// [`check`](Self::check), and that it is a helper: only one joins.
    pub(crate) fn check_join(&self) -> Result<()> {
        if self.kind == NodeKind::Main {
            return Err(StorageError::Invalid(format!(
                "`{}` is a main; only a helper joins",
                self.name
            )));
        }
        self.check()
    }

    /// The room as it is stored.
    pub(crate) fn room_json(&self) -> Result<Option<String>> {
        Ok(self.room.as_ref().map(serde_json::to_string).transpose()?)
    }
}

impl NodeKind {
    /// The columns `kind` and `place`.
    pub(crate) fn columns(&self) -> (&'static str, String) {
        match self {
            Self::Main => ("main", Place::Main.to_string()),
            Self::Helper { place } => ("helper", place.to_string()),
        }
    }

    pub(crate) fn from_columns(kind: &str, place: &str) -> Result<Self> {
        match kind {
            "main" => Ok(Self::Main),
            "helper" => place
                .parse()
                .map(|place| Self::Helper { place })
                .map_err(|error| StorageError::Corrupt(format!("a helper's place: {error}"))),
            _ => Err(StorageError::Corrupt(format!("the machine kind `{kind}`"))),
        }
    }
}

/// Whether `address` is a host name or an IP address (IPv6 in brackets) with a
/// port that isn't 0.
fn is_host_and_port(address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let host_is_valid = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(ip) => ip.parse::<Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        }
    };
    host_is_valid
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_a_host_and_a_port() {
        for address in [
            "main-a:1",
            "main_a.example:65535",
            "192.0.2.1:50052",
            "[::1]:50052",
        ] {
            assert!(is_host_and_port(address), "{address}");
        }
        for address in [
            "", "main-a", "apk_abc123", ":1", "main-a:", "main-a:0", "main-a:65536", "main-a:+1",
            "main-a:http", "main a:1", "::1:50052", "[main-a]:1", "[]:1", "[::1]", "a:b:1",
            "http://main-a:1", "u:p@main-a:1", "main-a:1/x", "main-a:1?x", "main-a:1#x",
        ] {
            assert!(!is_host_and_port(address), "{address}");
        }
    }

    #[test]
    fn a_kind_reads_back_from_its_columns_and_another_is_corrupt() {
        let helper = NodeKind::Helper {
            place: "gpu".parse().unwrap(),
        };
        for (kind, columns) in [
            (NodeKind::Main, ("main", "main")),
            (helper, ("helper", "gpu")),
        ] {
            let (stored, place) = kind.columns();
            assert_eq!((stored, place.as_str()), columns);
            assert_eq!(NodeKind::from_columns(stored, &place).unwrap(), kind);
        }
        for (kind, place) in [("server", "main"), ("helper", "main"), ("helper", "")] {
            let error = NodeKind::from_columns(kind, place).unwrap_err();
            assert!(matches!(error, StorageError::Corrupt(_)), "{error}");
        }
    }
}
