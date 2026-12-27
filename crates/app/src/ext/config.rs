use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use apollo_config::Config;
use apollo_domain::IpAddrExt;
use apollo_domain::place::ServerName;
use apollo_engine::webhook::WebhookSink;

pub(crate) trait ConfigExt: Sized {
    /// The config at `path`, or at the standard path if there is a file there;
    /// either must load.
    fn load_if_present(path: Option<&Path>) -> anyhow::Result<Option<Self>>;

    /// The listeners' ports checked on the addresses their hosts resolve to,
    /// before anything binds: validation compares the hosts as written, so a
    /// hostname that is another listener's IP passes it. A host that doesn't
    /// resolve is left to its listener, which reports it.
    fn check_ports(&self) -> anyhow::Result<()>;

    /// This instance's node id: `[app].node_id`, or one kept in the state directory
    /// for its upload directory (two instances on one machine with their own cache
    /// directories are two nodes), made on first use.
    fn node_id(&self) -> anyhow::Result<String>;

    /// The `[webhook]` sink, if there is one and it's enabled.
    fn webhook_sink(&self) -> anyhow::Result<Option<Arc<dyn WebhookSink>>>;
}

impl ConfigExt for Config {
    fn load_if_present(path: Option<&Path>) -> anyhow::Result<Option<Self>> {
        let path = match path {
            Some(path) => path.to_path_buf(),
            None => {
                let path = Config::default_path();
                match std::fs::metadata(&path) {
                    Ok(_) => path,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => {
                        return Err(
                            anyhow::Error::new(e).context(format!("reading {}", path.display()))
                        );
                    }
                }
            }
        };
        Config::load(Some(&path))
            .map(Some)
            .with_context(|| format!("loading {}", path.display()))
    }

    fn check_ports(&self) -> anyhow::Result<()> {
        let resolved: Vec<(&str, SocketAddr)> = self
            .listeners()
            .into_iter()
            .filter_map(|(field, host, port)| {
                let addr = (host, port).to_socket_addrs().ok()?.next()?;
                Some((field, addr))
            })
            .collect();
        let clashes = port_clashes(&resolved);
        if clashes.is_empty() {
            return Ok(());
        }
        Err(apollo_config::ConfigError::Validation(clashes)).context("config is invalid")
    }

    fn node_id(&self) -> anyhow::Result<String> {
        if let Some(node) = &self.app.node_id {
            return Ok(node.clone());
        }
        let uploads = match &self.app.cache_dir {
            Some(dir) => PathBuf::from(dir),
            None => dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("apollo"),
        };
        // The same string whether or not the directory exists yet (it's made by
        // the first upload), so the id doesn't change once it does.
        let uploads = std::path::absolute(&uploads).unwrap_or(uploads);
        let uploads = uploads
            .to_string_lossy()
            .trim_end_matches(std::path::MAIN_SEPARATOR)
            .to_string();
        // FNV-1a: a stable name for the directory, not a security boundary.
        let key = uploads.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        let path = crate::daemon::state_dir()?.join(format!("node-{key:016x}"));
        if let Some(id) = kept_node_id(&path)? {
            return Ok(id);
        }
        // Written aside, then linked into place: two starts racing agree on one.
        let id = format!("n-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, &id).with_context(|| format!("writing {}", tmp.display()))?;
        let linked = std::fs::hard_link(&tmp, &path);
        let _ = std::fs::remove_file(&tmp);
        match linked {
            Ok(()) => Ok(id),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                kept_node_id(&path)?.ok_or_else(|| anyhow!("{} is empty", path.display()))
            }
            Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
        }
    }

    fn webhook_sink(&self) -> anyhow::Result<Option<Arc<dyn WebhookSink>>> {
        match &self.webhook {
            Some(w) if w.enabled => {
                let secret = w
                    .secret
                    .as_ref()
                    .map(|s| apollo_proto::WebhookSecret::new(s.expose()))
                    .transpose()
                    .context("webhook.secret")?;
                let sink = apollo_server::GrpcWebhookSink::new(&w.url, secret)
                    .context("configuring webhook client")?;
                Ok(Some(Arc::new(sink) as Arc<dyn WebhookSink>))
            }
            _ => Ok(None),
        }
    }
}

/// The node id kept in the file `path`; `None` when there is none. Apollo
/// makes no reserved one, but a file can be changed by hand.
fn kept_node_id(path: &Path) -> anyhow::Result<Option<String>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(None);
    };
    let id = text.trim();
    if id.is_empty() {
        return Ok(None);
    }
    id.parse::<ServerName>()
        .with_context(|| format!("the node id kept in {}", path.display()))?;
    Ok(Some(id.to_string()))
}

/// A message for each two of `listeners` (field, address) that share a port
/// where their addresses overlap.
fn port_clashes(listeners: &[(&str, SocketAddr)]) -> Vec<String> {
    let mut clashes = Vec::new();
    for (i, &(field, addr)) in listeners.iter().enumerate() {
        for &(other, other_addr) in &listeners[..i] {
            if addr.port() == other_addr.port() && addr.ip().overlaps(other_addr.ip()) {
                clashes.push(format!(
                    "{field} {addr} is also {other} {other_addr}: give each listener its own port"
                ));
            }
        }
    }
    clashes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listeners_clash_where_their_resolved_addresses_overlap() {
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        let clashes = |listeners: &[(&str, &str)]| {
            let listeners: Vec<(&str, SocketAddr)> =
                listeners.iter().map(|&(f, a)| (f, at(a))).collect();
            port_clashes(&listeners)
        };
        assert_eq!(
            clashes(&[
                ("app.port", "127.0.0.1:8080"),
                ("metrics.port", "127.0.0.1:8080")
            ]),
            [
                "metrics.port 127.0.0.1:8080 is also app.port 127.0.0.1:8080: \
              give each listener its own port"
            ]
        );
        assert_eq!(
            clashes(&[
                ("app.port", "0.0.0.0:8080"),
                ("metrics.port", "127.0.0.1:8080")
            ])
            .len(),
            1
        );
        assert_eq!(
            clashes(&[("app.port", "[::]:8080"), ("metrics.port", "10.0.0.5:8080")]).len(),
            1
        );
        let apart: &[&[(&str, &str)]] = &[
            &[
                ("app.port", "[::1]:8080"),
                ("metrics.port", "127.0.0.1:8080"),
            ],
            &[
                ("app.port", "127.0.0.1:8080"),
                ("metrics.port", "127.0.0.1:8081"),
            ],
            &[
                ("app.port", "10.0.0.5:8080"),
                ("metrics.port", "10.0.0.6:8080"),
            ],
        ];
        for listeners in apart {
            assert_eq!(clashes(listeners), Vec::<String>::new(), "{listeners:?}");
        }
    }

    #[test]
    fn a_hostname_that_is_another_listeners_address_fails_the_start() {
        // Resolving `localhost` reads the hosts file; nothing binds.
        let local = ("localhost", 0)
            .to_socket_addrs()
            .unwrap()
            .next()
            .unwrap()
            .ip();
        let config = |metrics: &str| {
            let toml = format!(
                "[app]\nendpoint = \"localhost\"\nport = 9464\n\
                 [metrics]\nenabled = true\nendpoint = \"{metrics}\"\n"
            );
            let config = toml.parse::<Config>().unwrap();
            // Validation compares the hosts as written: it can't tell.
            config.validate().expect("valid as written");
            config
        };
        let err = config(&local.to_string()).check_ports().unwrap_err();
        let addr = SocketAddr::new(local, 9464);
        assert!(
            format!("{err:#}").contains(&format!(
                "metrics.port {addr} is also app.port {addr}: give each listener its own port"
            )),
            "{err:#}"
        );
        // The other loopback address is apart.
        let other = if local.is_ipv4() { "::1" } else { "127.0.0.1" };
        config(other).check_ports().unwrap();
    }

    #[test]
    fn a_node_id_kept_in_the_state_folder_follows_the_rule_of_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node-1");
        assert_eq!(kept_node_id(&path).unwrap(), None, "no file");
        let kept = |text: &str| {
            std::fs::write(&path, text).unwrap();
            kept_node_id(&path)
        };
        assert_eq!(kept("\n").unwrap(), None);
        assert_eq!(
            kept("n-0123456789ab\n").unwrap().as_deref(),
            Some("n-0123456789ab")
        );
        for name in ["main", "any", "prefer", "only", "a b"] {
            let error = format!("{:#}", kept(name).unwrap_err());
            let named = format!(
                "the node id kept in {}: place or server name `{name}` is invalid: ",
                path.display()
            );
            assert!(error.starts_with(&named), "{error}");
        }
    }

    #[tokio::test]
    async fn a_disabled_webhook_builds_no_sink() {
        let config = |toml: &str| toml.parse::<Config>().unwrap();
        let on = "[webhook]\nurl = \"http://127.0.0.1:1\"\n";
        assert!(config(on).webhook_sink().unwrap().is_some());
        let off = format!("{on}enabled = false\n");
        assert!(config(&off).webhook_sink().unwrap().is_none());
        assert!(config("").webhook_sink().unwrap().is_none());
    }
}
