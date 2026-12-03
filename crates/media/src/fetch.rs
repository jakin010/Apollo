//! Input retrieval. Tries `main`, then `fallback`; local paths and `file://` are
//! used in place, `http(s)://` is downloaded to a temp file under the configured
//! [`FetchLimits`] (allowed schemes, a private-address / SSRF guard, a byte cap
//! and timeouts). Downloads stream straight to disk, so the byte cap bounds disk use, not
//! memory.
//!
//! Local-filesystem inputs are gated by [`FetchLimits::allow_local_files`] and
//! must canonicalize inside one of [`FetchLimits::local_roots`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;

use apollo_domain::{RedactedSource, Url};

use crate::error::MediaError;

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

/// A locally-available media file. If it was downloaded, the temp dir is held
/// open until this value drops.
pub struct LocalMedia {
    path: PathBuf,
    used_fallback: bool,
    _temp: Option<tempfile::TempDir>,
}

impl LocalMedia {
    /// Path to the file on local disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this content came from the `fallback` source rather than `main`.
    pub fn used_fallback(&self) -> bool {
        self.used_fallback
    }

    /// Adopt an existing local file (e.g. a `ClassifyStream` upload) without
    /// fetching. Not owned by a temp dir, so it is never removed on drop — the
    /// caller owns its lifecycle.
    pub fn adopt(path: PathBuf) -> Self {
        Self {
            path,
            used_fallback: false,
            _temp: None,
        }
    }

    /// Read the whole file into memory (used for images).
    pub fn read_bytes(&self) -> Result<Vec<u8>, MediaError> {
        std::fs::read(&self.path)
            .map_err(|e| MediaError::Io(format!("reading {:?}: {e}", self.path)))
    }
}

/// Resolve a [`Url`], trying `main` then `fallback`, subject to `limits`.
pub async fn fetch(url: &Url, limits: &FetchLimits) -> Result<LocalMedia, MediaError> {
    let mut errors = Vec::new();
    let mut transient = false;
    match resolve(&url.main, limits).await {
        Ok(m) => return Ok(m),
        Err(e) => {
            transient |= e.is_transient();
            errors.push(format!(
                "main <{}>: {e}",
                RedactedSource::from(url.main.as_str())
            ));
        }
    }
    if let Some(fallback) = &url.fallback {
        match resolve(fallback, limits).await {
            Ok(mut m) => {
                m.used_fallback = true;
                return Ok(m);
            }
            Err(e) => {
                transient |= e.is_transient();
                errors.push(format!(
                    "fallback <{}>: {e}",
                    RedactedSource::from(fallback.as_str())
                ));
            }
        }
    }
    Err(MediaError::AllSourcesFailed {
        input: RedactedSource::from(url.main.as_str()).to_string(),
        errors,
        transient,
    })
}

/// Whether `src` names a file on this machine (`file://` or a bare path)
/// rather than a URL to download: as [`fetch`] resolves it.
pub fn is_local_source(src: &str) -> bool {
    src.starts_with("file://") || !src.contains("://")
}

async fn resolve(src: &str, limits: &FetchLimits) -> Result<LocalMedia, MediaError> {
    if let Some(rest) = src.strip_prefix("file://") {
        return local(rest, limits);
    }
    if let Some((scheme, _)) = src.split_once("://") {
        // A URL with an explicit scheme: it must be permitted, then downloaded.
        if !limits
            .allowed_schemes
            .iter()
            .any(|s| s.eq_ignore_ascii_case(scheme))
        {
            return Err(MediaError::Refused(format!(
                "scheme '{scheme}' is not allowed"
            )));
        }
        return download(src, limits).await;
    }
    local(src, limits)
}

/// Resolve a local-path input under the local-file policy: access is off unless
/// `allow_local_files` is set, and even then the path must canonicalize (resolving
/// `..` and symlinks) inside one of `local_roots`. This is the gate that keeps an
/// untrusted request from reading arbitrary files (e.g. `file:///etc/passwd`).
///
/// A missing file and a file outside the roots produce the same error, so a
/// caller cannot use the error text to probe which paths exist on the server.
fn local(path: &str, limits: &FetchLimits) -> Result<LocalMedia, MediaError> {
    if !limits.allow_local_files {
        return Err(MediaError::Refused(
            "local file inputs are disabled (enable limits.allow_local_files and set limits.local_roots)"
                .into(),
        ));
    }
    let denied = || {
        MediaError::Refused(format!(
            "local path {path:?} does not exist or is outside the permitted roots"
        ))
    };
    let canonical = std::fs::canonicalize(path).map_err(|_| denied())?;
    let inside_root = limits.local_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|r| canonical.starts_with(&r))
            .unwrap_or(false)
    });
    if !inside_root || !canonical.is_file() {
        return Err(denied());
    }
    Ok(LocalMedia {
        path: canonical,
        used_fallback: false,
        _temp: None,
    })
}

/// `fut`'s output, or the error `expired` makes once `limit` is over.
async fn within<T>(
    limit: Option<Duration>, fut: impl Future<Output = T>,
    expired: impl FnOnce(Duration) -> MediaError,
) -> Result<T, MediaError> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, fut)
            .await
            .map_err(|_| expired(limit)),
        None => Ok(fut.await),
    }
}

/// Download `url_str` to a temp file, within [`FetchLimits::download_timeout`].
async fn download(url_str: &str, limits: &FetchLimits) -> Result<LocalMedia, MediaError> {
    within(
        limits.download_timeout,
        download_untimed(url_str, limits),
        |limit| {
            MediaError::Http(format!(
                "{}: not downloaded within {limit:?} ([limits].download_timeout)",
                RedactedSource::from(url_str)
            ))
        },
    )
    .await?
}

/// [`download`] without its overall limit.
async fn download_untimed(url_str: &str, limits: &FetchLimits) -> Result<LocalMedia, MediaError> {
    let shown = RedactedSource::from(url_str);
    // The source is left out here: a string that does not parse may hold
    // userinfo the parser could not split off, and fetch() names the source.
    let url = reqwest::Url::parse(url_str)
        .map_err(|e| MediaError::Refused(format!("invalid URL: {e}")))?;
    let host = url
        .host_str()
        .ok_or_else(|| MediaError::Refused(format!("URL has no host: {shown}")))?
        .to_string();

    let connect_expired = |limit| {
        MediaError::Http(format!(
            "{shown}: not connected within {limit:?} ([limits].connect_timeout)"
        ))
    };
    let read_expired = |limit| {
        MediaError::Http(format!(
            "{shown}: nothing received for {limit:?} ([limits].read_timeout)"
        ))
    };
    let started = Instant::now();

    // Redirects are disabled so a 30x cannot bounce us to an internal address.
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if limits.block_private_ips {
        let port = url.port_or_known_default().unwrap_or(443);
        // Pin a domain to the vetted address (defeats DNS rebinding to internal
        // IPs). An IP literal is connected to as written, so it needs no pin.
        let vetted = vet_host(&host, port);
        let vetted = match limits.connect_timeout {
            Some(limit) => within(Some(limit), vetted, connect_expired).await?,
            None => within(limits.read_timeout, vetted, read_expired).await?,
        };
        if let Some(addr) = vetted? {
            builder = builder.resolve(&host, addr);
        }
    }
    // Connecting gets what the lookup left of its time.
    if let Some(limit) = limits.connect_timeout {
        let left = limit.saturating_sub(started.elapsed());
        builder = builder.connect_timeout(left.max(Duration::from_millis(1)));
    }
    // Only these limits apply, not the 30 s the client sets on Linux.
    #[cfg(target_os = "linux")]
    {
        builder = builder.tcp_user_timeout(None);
    }
    let client = builder
        .build()
        .map_err(|e| MediaError::Http(format!("building http client: {e}")))?;

    // One limit for everything up to the response's head. Where connecting
    // ends isn't known here, so what it left of its time counts as well.
    let head_limit = limits
        .read_timeout
        .map(|read| read.saturating_add(limits.connect_timeout.unwrap_or_default()));
    let left = head_limit.map(|limit| limit.saturating_sub(started.elapsed()));
    let mut resp = within(left, client.get(url.clone()).send(), |_| {
        MediaError::Http(format!(
            "{shown}: no answer within {:?} ([limits].connect_timeout and [limits].read_timeout)",
            head_limit.unwrap_or_default()
        ))
    })
    .await?
    .map_err(|e| match limits.connect_timeout {
        // Also an OS-level timeout, but only one that took that long.
        Some(limit) if e.is_connect() && e.is_timeout() && started.elapsed() >= limit => {
            connect_expired(limit)
        }
        _ => MediaError::Http(format!("requesting {shown}: {}", e.without_url())),
    })?;

    let status = resp.status();
    if !status.is_success() {
        let msg = format!("{shown}: HTTP {status}");
        // 5xx, 408 and 429 may succeed later; anything else (404, 403, a 30x we
        // refuse to follow, ...) will not.
        let retryable = status.is_server_error()
            || status == reqwest::StatusCode::REQUEST_TIMEOUT
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
        return Err(if retryable {
            MediaError::Http(msg)
        } else {
            MediaError::Refused(msg)
        });
    }

    if let (Some(max), Some(len)) = (limits.max_download_bytes, resp.content_length())
        && len > max
    {
        return Err(MediaError::Refused(format!(
            "{shown}: content-length {len} exceeds limit of {max} bytes"
        )));
    }

    // Stream the body to disk so a large download never sits in memory. The
    // file name is fixed and only carries an allow-listed media extension: the
    // URL's own name could otherwise steer ffmpeg's format detection (e.g. an
    // `.m3u8` playlist) or contain path separators.
    let dir = tempfile::tempdir().map_err(|e| MediaError::Io(format!("temp dir: {e}")))?;
    let path = dir.path().join(safe_file_name(url.path()));
    // Created right here, not in a blocking task: dropped while one ran (a
    // timeout, a cancel), the download could miss the file when it removes the
    // temp dir.
    let mut file = std::fs::File::create(&path)
        .map(tokio::fs::File::from_std)
        .map_err(|e| MediaError::Io(format!("creating {:?}: {e}", path)))?;
    let mut written: u64 = 0;
    while let Some(chunk) = within(limits.read_timeout, resp.chunk(), read_expired)
        .await?
        .map_err(|e| MediaError::Http(format!("reading body of {shown}: {}", e.without_url())))?
    {
        written += chunk.len() as u64;
        if let Some(max) = limits.max_download_bytes
            && written > max
        {
            return Err(MediaError::Refused(format!(
                "{shown}: download exceeds limit of {max} bytes"
            )));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| MediaError::Io(format!("writing {:?}: {e}", path)))?;
    }
    file.flush()
        .await
        .map_err(|e| MediaError::Io(format!("flushing {:?}: {e}", path)))?;

    Ok(LocalMedia {
        path,
        used_fallback: false,
        _temp: Some(dir),
    })
}

/// Media extensions a downloaded file may keep (as a decoding hint). Anything
/// else — notably playlist / concat formats such as `m3u8` or `ffconcat` — is
/// dropped.
const SAFE_EXTENSIONS: &[&str] = &[
    "3gp", "avi", "bmp", "flv", "gif", "jpeg", "jpg", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg",
    "png", "tif", "tiff", "ts", "webm", "webp", "wmv",
];

/// The local file name for a download: always `input`, plus the URL path's
/// extension when it is a known media extension.
fn safe_file_name(url_path: &str) -> String {
    let last = url_path.rsplit('/').next().unwrap_or("");
    let ext = last
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| SAFE_EXTENSIONS.contains(&e.as_str()));
    match ext {
        Some(e) => format!("input.{e}"),
        None => "input".to_string(),
    }
}

/// The IP address a URL host names literally: `1.2.3.4`, or `[2606::1]` with the
/// brackets a URL puts around an IPv6 address.
fn literal_ip(host: &str) -> Option<IpAddr> {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .parse()
        .ok()
}

/// Vet a URL host, rejecting any private/loopback/link-local address. A domain is
/// resolved and a vetted public socket address returned to pin the connection
/// to; an IP literal is checked as written and returns `None`.
async fn vet_host(host: &str, port: u16) -> Result<Option<SocketAddr>, MediaError> {
    if host.eq_ignore_ascii_case("localhost") {
        return Err(MediaError::Refused(
            "refusing to fetch from 'localhost'".into(),
        ));
    }
    if let Some(ip) = literal_ip(host) {
        if is_blocked_ip(ip) {
            return Err(MediaError::Refused(format!(
                "refusing to fetch from non-public address ({host})"
            )));
        }
        return Ok(None);
    }
    let mut chosen: Option<SocketAddr> = None;
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| MediaError::Http(format!("resolving {host}: {e}")))?;
    for addr in addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(MediaError::Refused(format!(
                "refusing to fetch from non-public address ({host})"
            )));
        }
        chosen.get_or_insert(addr);
    }
    chosen
        .map(Some)
        .ok_or_else(|| MediaError::Http(format!("{host} did not resolve to any address")))
}

/// Whether an address is private, loopback, link-local, or otherwise non-public.
fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_multicast()
        || a == 0 // 0.0.0.0/8 "this network"
        || a >= 240 // 240.0.0.0/4 reserved
        || (a == 100 && (b & 0xc0) == 0x40) // 100.64.0.0/10 CGNAT
        || (a == 198 && (b & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
}

fn is_blocked_v6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    // An IPv4 address embedded in IPv6 is judged as that IPv4 address.
    let embedded_v4 =
        |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local
        || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 documentation
        || (s[0] == 0x2001 && s[1] == 0x0000) // 2001::/32 Teredo (obfuscated IPv4)
        // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible)
        || v6.to_ipv4().is_some_and(is_blocked_v4)
        // 64:ff9b::/96 NAT64
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0]
            && is_blocked_v4(embedded_v4(s[6], s[7])))
        // 2002::/16 6to4
        || (s[0] == 0x2002 && is_blocked_v4(embedded_v4(s[1], s[2])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(s: &str) -> bool {
        is_blocked_ip(s.parse().unwrap())
    }

    #[test]
    fn blocks_non_public_addresses() {
        for ip in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "0.0.0.0",
            "100.64.0.1", "198.18.0.1", "224.0.0.1", "240.0.0.1", "255.255.255.255", "192.0.0.8",
            "::1", "::", "fc00::1", "fd00:ec2::254", "fe80::1", "::ffff:127.0.0.1", "::127.0.0.1",
            "64:ff9b::a9fe:a9fe", // NAT64 of 169.254.169.254
            "2002:7f00:1::",      // 6to4 of 127.0.0.1
            "2001::1", "2001:db8::1", "ff02::1",
        ] {
            assert!(blocked(ip), "{ip} should be blocked");
        }
    }

    #[test]
    fn allows_public_addresses() {
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "64:ff9b::808:808", // NAT64 of 8.8.8.8
            "2002:808:808::",   // 6to4 of 8.8.8.8
        ] {
            assert!(!blocked(ip), "{ip} should be allowed");
        }
    }

    #[test]
    fn download_names_keep_only_safe_extensions() {
        assert_eq!(safe_file_name("/videos/clip.MP4"), "input.mp4");
        assert_eq!(safe_file_name("/a/b/photo.jpeg"), "input.jpeg");
        assert_eq!(safe_file_name("/live/index.m3u8"), "input");
        assert_eq!(safe_file_name("/list.ffconcat"), "input");
        assert_eq!(safe_file_name("/..\\..\\evil.mp4"), "input.mp4");
        assert_eq!(safe_file_name("/"), "input");
        assert_eq!(safe_file_name(""), "input");
    }

    #[tokio::test]
    async fn local_files_are_gated_and_errors_do_not_leak_existence() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("a.png");
        std::fs::write(&inside, b"x").unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();

        let off = FetchLimits::default();
        let err = local(inside.to_str().unwrap(), &off).err().unwrap();
        assert!(!err.is_transient());

        let on = FetchLimits {
            allow_local_files: true,
            local_roots: vec![root.path().to_path_buf()],
            ..FetchLimits::default()
        };
        assert!(local(inside.to_str().unwrap(), &on).is_ok());

        // "Missing" and "exists but outside the roots" read identically.
        let missing_path = "/definitely/not/here.png";
        let outside_path = outside.path().to_str().unwrap();
        let missing = local(missing_path, &on).err().unwrap().to_string();
        let outside = local(outside_path, &on).err().unwrap().to_string();
        assert_eq!(
            missing.replace(missing_path, "<p>"),
            outside.replace(outside_path, "<p>")
        );
    }

    fn url_host(url: &str) -> String {
        reqwest::Url::parse(url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn literal_ip_reads_ipv4_and_bracketed_ipv6_hosts_but_not_domains() {
        assert_eq!(literal_ip("93.184.216.34"), "93.184.216.34".parse().ok());
        assert_eq!(literal_ip("[2606:4700::1]"), "2606:4700::1".parse().ok());
        assert_eq!(literal_ip("example.com"), None);
        assert_eq!(literal_ip("[example.com]"), None);
        assert_eq!(literal_ip("[2606:4700::1"), None);
        assert_eq!(literal_ip(""), None);
    }

    #[tokio::test]
    async fn a_public_ipv6_literal_host_is_accepted_without_dns() {
        let host = url_host("http://[2606:4700:4700::1111]/a.png");
        assert_eq!(vet_host(&host, 80).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_public_ipv4_literal_host_is_accepted_without_a_pin() {
        let host = url_host("http://93.184.216.34/a.png");
        assert_eq!(vet_host(&host, 80).await.unwrap(), None);
    }

    #[tokio::test]
    async fn non_public_ip_literal_urls_are_refused_and_not_retried() {
        for url in [
            "http://[::1]:1/a.png",
            "http://[::ffff:127.0.0.1]:1/a.png",
            "http://[fe80::1]:1/a.png",
            "http://[fd00:ec2::254]/a.png",
            "http://127.0.0.1:1/a.png",
            "http://169.254.169.254/a.png",
        ] {
            let err = fetch(
                &Url {
                    main: url.into(),
                    fallback: None,
                },
                &FetchLimits::default(),
            )
            .await
            .err()
            .unwrap();
            assert!(!err.is_transient(), "{url}: {err}");
            assert!(
                err.to_string().contains("non-public address"),
                "{url}: {err}"
            );
        }
    }

    const SECRETS: [&str; 3] = ["alice", "SECRETPW", "TOKEN123"];

    fn assert_redacted(err: &MediaError) {
        let text = err.to_string();
        for secret in SECRETS {
            assert!(!text.contains(secret), "{secret} leaked into: {text}");
        }
    }

    async fn fetch_one(main: &str, limits: &FetchLimits) -> MediaError {
        let url = Url {
            main: main.into(),
            fallback: None,
        };
        fetch(&url, limits).await.err().unwrap()
    }

    fn loopback_limits() -> FetchLimits {
        FetchLimits {
            block_private_ips: false,
            ..FetchLimits::default()
        }
    }

    /// Serves one connection on 127.0.0.1: reads the request head, writes
    /// `response` and closes. Returns the port.
    async fn serve_once(response: &'static [u8]) -> u16 {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..n]);
            }
            socket.write_all(response).await.unwrap();
            socket.shutdown().await.ok();
        });
        port
    }

    /// Accepts one connection on 127.0.0.1, writes `pieces` with `gap` before
    /// each, then holds the connection open. Returns the port.
    async fn serve_slowly(pieces: Vec<&'static [u8]>, gap: Duration) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            for piece in pieces {
                tokio::time::sleep(gap).await;
                if socket.write_all(piece).await.is_err() {
                    return;
                }
            }
            std::future::pending::<()>().await;
        });
        port
    }

    const OK_100: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n";

    fn ms(ms: u64) -> Option<Duration> {
        Some(Duration::from_millis(ms))
    }

    fn assert_timed_out(err: &MediaError, key: &str) {
        let text = err.to_string();
        assert!(text.contains(&format!("[limits].{key}")), "{text}");
        assert!(err.is_transient(), "{text}");
        assert_redacted(err);
    }

    #[tokio::test]
    async fn a_server_that_never_answers_runs_into_the_read_timeout() {
        let port = serve_slowly(vec![], Duration::ZERO).await;
        let limits = FetchLimits {
            connect_timeout: ms(100),
            read_timeout: ms(100),
            ..loopback_limits()
        };
        assert_timed_out(&fetch_one(&secret_url(port), &limits).await, "read_timeout");
    }

    #[tokio::test]
    async fn without_a_connect_timeout_the_read_timeout_covers_connecting() {
        let port = serve_slowly(vec![], Duration::ZERO).await;
        let limits = FetchLimits {
            connect_timeout: None,
            read_timeout: ms(100),
            ..loopback_limits()
        };
        assert_timed_out(&fetch_one(&secret_url(port), &limits).await, "read_timeout");
    }

    #[tokio::test]
    async fn a_body_that_stalls_runs_into_the_read_timeout() {
        let port = serve_slowly(vec![OK_100, b"some"], Duration::ZERO).await;
        let limits = FetchLimits {
            read_timeout: ms(200),
            ..loopback_limits()
        };
        assert_timed_out(&fetch_one(&secret_url(port), &limits).await, "read_timeout");
    }

    #[tokio::test]
    async fn a_body_that_trickles_runs_into_the_download_timeout() {
        let mut pieces = vec![OK_100];
        pieces.extend([b"x".as_slice(); 90]);
        let port = serve_slowly(pieces, Duration::from_millis(50)).await;
        let limits = FetchLimits {
            read_timeout: ms(2_000),
            download_timeout: ms(400),
            ..loopback_limits()
        };
        let err = fetch_one(&secret_url(port), &limits).await;
        assert_timed_out(&err, "download_timeout");
    }

    #[tokio::test]
    async fn a_slow_download_whose_gaps_are_short_goes_past_the_read_timeout() {
        let head = b"HTTP/1.1 200 OK\r\ncontent-length: 8\r\n\r\n".as_slice();
        let mut pieces = vec![head];
        pieces.extend([b"x".as_slice(); 8]);
        let port = serve_slowly(pieces, Duration::from_millis(100)).await;
        let limits = FetchLimits {
            read_timeout: ms(600),
            ..loopback_limits()
        };
        let url = Url {
            main: secret_url(port),
            fallback: None,
        };
        let media = fetch(&url, &limits).await.unwrap();
        assert_eq!(media.read_bytes().unwrap(), b"xxxxxxxx");
    }

    #[tokio::test]
    async fn a_tls_handshake_nobody_answers_runs_into_the_connect_timeout() {
        let port = serve_slowly(vec![], Duration::ZERO).await;
        let limits = FetchLimits {
            connect_timeout: ms(100),
            ..loopback_limits()
        };
        let url = secret_url(port).replace("http://", "https://");
        assert_timed_out(&fetch_one(&url, &limits).await, "connect_timeout");
    }

    #[tokio::test]
    async fn without_timeouts_a_stalled_download_waits() {
        let port = serve_slowly(vec![OK_100], Duration::ZERO).await;
        let limits = FetchLimits {
            connect_timeout: None,
            read_timeout: None,
            download_timeout: None,
            ..loopback_limits()
        };
        let secret = secret_url(port);
        let waited =
            tokio::time::timeout(Duration::from_millis(300), fetch_one(&secret, &limits)).await;
        assert!(waited.is_err());
    }

    #[tokio::test]
    async fn the_fallback_gets_its_own_time_after_main_timed_out() {
        let stalled = serve_slowly(vec![], Duration::ZERO).await;
        let good = serve_once(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok").await;
        let limits = FetchLimits {
            download_timeout: ms(500),
            ..loopback_limits()
        };
        let url = Url {
            main: secret_url(stalled),
            fallback: Some(secret_url(good)),
        };
        let media = fetch(&url, &limits).await.unwrap();
        assert!(media.used_fallback());
        assert_eq!(media.read_bytes().unwrap(), b"ok");
    }

    fn secret_url(port: u16) -> String {
        format!("http://alice:SECRETPW@127.0.0.1:{port}/a.png?sig=TOKEN123")
    }

    #[tokio::test]
    async fn a_refused_scheme_error_names_both_sources_without_credentials_or_query() {
        let url = Url {
            main: "ftp://alice:SECRETPW@example.com/a.png?sig=TOKEN123".into(),
            fallback: Some("gopher://alice:SECRETPW@example.com/b.png#TOKEN123".into()),
        };
        let err = fetch(&url, &FetchLimits::default()).await.err().unwrap();
        assert_redacted(&err);
        let text = err.to_string();
        assert!(text.contains("ftp://example.com/a.png?…"), "{text}");
        assert!(text.contains("gopher://example.com/b.png#…"), "{text}");
        let MediaError::AllSourcesFailed { input, .. } = err else {
            panic!("expected AllSourcesFailed");
        };
        assert_eq!(input, "ftp://example.com/a.png?…");
    }

    #[tokio::test]
    async fn a_non_public_address_error_carries_no_credentials_or_query() {
        let err = fetch_one(&secret_url(1), &FetchLimits::default()).await;
        assert_redacted(&err);
    }

    #[tokio::test]
    async fn an_unparseable_url_error_carries_no_credentials_or_query() {
        let err = fetch_one(
            "http://alice:SECRETPW@exa mple.com/a.png?sig=TOKEN123",
            &FetchLimits::default(),
        )
        .await;
        assert_redacted(&err);
        assert!(err.to_string().contains("invalid URL"), "{err}");
    }

    #[tokio::test]
    async fn an_unparseable_url_with_a_slash_in_the_password_carries_no_password() {
        let err = fetch_one(
            "https://alice:SECRET/PW@host/a.png",
            &FetchLimits::default(),
        )
        .await;
        let text = err.to_string();
        assert!(text.contains("invalid URL"), "{text}");
        for secret in ["alice", "SECRET"] {
            assert!(!text.contains(secret), "{secret} leaked into: {text}");
        }
    }

    #[tokio::test]
    async fn an_unparseable_url_with_a_question_mark_in_the_password_carries_no_password() {
        let err = fetch_one("http://alice:SECRET?PW@host/", &FetchLimits::default()).await;
        let text = err.to_string();
        assert!(text.contains("invalid URL"), "{text}");
        for secret in ["alice", "SECRET"] {
            assert!(!text.contains(secret), "{secret} leaked into: {text}");
        }
    }

    #[tokio::test]
    async fn a_connection_error_carries_no_credentials_or_query() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = fetch_one(&secret_url(port), &loopback_limits()).await;
        assert!(err.is_transient(), "{err}");
        assert_redacted(&err);
    }

    #[tokio::test]
    async fn an_http_status_error_carries_no_credentials_or_query() {
        let port = serve_once(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await;
        let err = fetch_one(&secret_url(port), &loopback_limits()).await;
        let text = err.to_string();
        assert!(text.contains("HTTP 404"), "{text}");
        assert!(
            text.contains(&format!("127.0.0.1:{port}/a.png?…")),
            "{text}"
        );
        assert_redacted(&err);
    }

    #[tokio::test]
    async fn a_content_length_over_the_cap_error_carries_no_credentials_or_query() {
        let port = serve_once(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n").await;
        let limits = FetchLimits {
            max_download_bytes: Some(10),
            ..loopback_limits()
        };
        let err = fetch_one(&secret_url(port), &limits).await;
        assert!(err.to_string().contains("content-length 100"), "{err}");
        assert_redacted(&err);
    }

    #[tokio::test]
    async fn a_streamed_body_over_the_cap_error_carries_no_credentials_or_query() {
        let port = serve_once(
            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n14\r\n01234567890123456789\r\n0\r\n\r\n",
        )
        .await;
        let limits = FetchLimits {
            max_download_bytes: Some(10),
            ..loopback_limits()
        };
        let err = fetch_one(&secret_url(port), &limits).await;
        assert!(err.to_string().contains("download exceeds limit"), "{err}");
        assert_redacted(&err);
    }

    #[tokio::test]
    async fn a_truncated_body_error_carries_no_credentials_or_query() {
        let port = serve_once(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nshort").await;
        let err = fetch_one(&secret_url(port), &loopback_limits()).await;
        assert!(err.to_string().contains("reading body"), "{err}");
        assert_redacted(&err);
    }

    #[tokio::test]
    async fn refused_schemes_are_not_transient() {
        let url = Url {
            main: "ftp://example.com/a.png".into(),
            fallback: Some("gopher://example.com/b.png".into()),
        };
        let err = fetch(&url, &FetchLimits::default()).await.err().unwrap();
        assert!(!err.is_transient());
    }
}
