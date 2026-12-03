use std::path::PathBuf;
use std::time::Duration;

/// Limits applied to remote (`http(s)://`) fetches.
#[derive(Debug, Clone)]
pub struct FetchLimits {
    /// URL schemes permitted for remote fetches (e.g. `http`, `https`).
    pub allowed_schemes: Vec<String>,
    /// Reject hosts that resolve to private / loopback / link-local addresses,
    /// and pin the connection to a vetted public address (anti-rebinding).
    pub block_private_ips: bool,
    /// Hard cap on downloaded bytes; the download aborts once exceeded. `None`
    /// means unlimited.
    pub max_download_bytes: Option<u64>,
    /// How long connecting may take: the DNS lookup, TCP and TLS together.
    /// `None` means no limit of its own ([`Self::read_timeout`] then covers
    /// connecting too).
    pub connect_timeout: Option<Duration>,
    /// Longest wait for the next piece of the content. The first answer may
    /// take this and [`Self::connect_timeout`] together. `None` means no limit.
    pub read_timeout: Option<Duration>,
    /// How long one source's whole download may take. `None` means no limit.
    pub download_timeout: Option<Duration>,
    /// Allow `file://` and bare local-path inputs. When `false`, both are refused
    /// (remote `http(s)` fetches are unaffected).
    pub allow_local_files: bool,
    /// Directories a local path must canonicalize inside to be accepted (resolving
    /// `..` and symlinks). Empty means no local path is permitted, even when
    /// `allow_local_files` is set.
    pub local_roots: Vec<PathBuf>,
}

impl Default for FetchLimits {
    fn default() -> Self {
        FetchLimits {
            allowed_schemes: vec!["http".to_string(), "https".to_string()],
            block_private_ips: true,
            max_download_bytes: Some(512 * 1024 * 1024),
            connect_timeout: Some(Duration::from_secs(10)),
            read_timeout: Some(Duration::from_secs(30)),
            download_timeout: Some(Duration::from_secs(600)),
            allow_local_files: false,
            local_roots: Vec::new(),
        }
    }
}
