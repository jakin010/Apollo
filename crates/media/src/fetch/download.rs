use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use apollo_domain::RedactedSource;
use tokio::io::AsyncWriteExt;

use super::LocalMedia;
use crate::dto::FetchLimits;
use crate::error::MediaError;
use crate::ext::IpAddrExt;

impl LocalMedia {
    /// Download `url_str` to a temp file, within [`FetchLimits::download_timeout`].
    pub(super) async fn download(url_str: &str, limits: &FetchLimits) -> Result<Self, MediaError> {
        within(
            limits.download_timeout,
            Self::download_untimed(url_str, limits),
            |limit| {
                MediaError::Http(format!(
                    "{}: not downloaded within {limit:?} ([limits].download_timeout)",
                    RedactedSource::from(url_str)
                ))
            },
        )
        .await?
    }

    /// [`Self::download`] without its overall limit.
    async fn download_untimed(url_str: &str, limits: &FetchLimits) -> Result<Self, MediaError> {
        let shown = RedactedSource::from(url_str);
        // The source is left out here: a string that does not parse may hold
        // userinfo the parser could not split off, and LocalMedia::fetch names the source.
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
            return Err(MediaError::TooLarge(format!(
                "{shown}: content-length {len} exceeds limit of {max} bytes"
            )));
        }

        // Stream the body to disk so a large download never sits in memory. The
        // file name is fixed and only carries an allow-listed media extension: the
        // URL's own name could otherwise steer ffmpeg's format detection (e.g. an
        // `.m3u8` playlist) or contain path separators.
        let dir = tempfile::tempdir().map_err(|e| MediaError::writing_temp("temp dir", &e))?;
        let path = dir.path().join(safe_file_name(url.path()));
        // Created right here, not in a blocking task: dropped while one ran (a
        // timeout, a cancel), the download could miss the file when it removes the
        // temp dir.
        let mut file = std::fs::File::create(&path)
            .map(tokio::fs::File::from_std)
            .map_err(|e| MediaError::writing_temp(format_args!("creating {path:?}"), &e))?;
        let mut written: u64 = 0;
        while let Some(chunk) = within(limits.read_timeout, resp.chunk(), read_expired)
            .await?
            .map_err(|e| {
                MediaError::Http(format!("reading body of {shown}: {}", e.without_url()))
            })?
        {
            written += chunk.len() as u64;
            if let Some(max) = limits.max_download_bytes
                && written > max
            {
                return Err(MediaError::TooLarge(format!(
                    "{shown}: download exceeds limit of {max} bytes"
                )));
            }
            let wrote = file.write_all(&chunk).await;
            #[cfg(test)]
            let wrote = wrote.and(super::tests::injected_write_error());
            wrote.map_err(|e| MediaError::writing_temp(format_args!("writing {path:?}"), &e))?;
        }
        file.flush()
            .await
            .map_err(|e| MediaError::writing_temp(format_args!("flushing {path:?}"), &e))?;

        Ok(Self::new(path, Some(dir)))
    }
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

/// Media extensions a downloaded file may keep (as a decoding hint). Anything
/// else — notably playlist / concat formats such as `m3u8` or `ffconcat` — is
/// dropped.
const SAFE_EXTENSIONS: &[&str] = &[
    "3gp", "avi", "bmp", "flv", "gif", "jpeg", "jpg", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg",
    "png", "tif", "tiff", "ts", "webm", "webp", "wmv",
];

/// The local file name for a download: always `input`, plus the URL path's
/// extension when it is a known media extension.
pub(super) fn safe_file_name(url_path: &str) -> String {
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
pub(super) fn literal_ip(host: &str) -> Option<IpAddr> {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .parse()
        .ok()
}

/// Vet a URL host, rejecting any private/loopback/link-local address. A domain is
/// resolved and a vetted public socket address returned to pin the connection
/// to; an IP literal is checked as written and returns `None`.
pub(super) async fn vet_host(host: &str, port: u16) -> Result<Option<SocketAddr>, MediaError> {
    if host.eq_ignore_ascii_case("localhost") {
        return Err(MediaError::Refused(
            "refusing to fetch from 'localhost'".into(),
        ));
    }
    if let Some(ip) = literal_ip(host) {
        if ip.is_non_public() {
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
        if addr.ip().is_non_public() {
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
