use std::cell::RefCell;
use std::io::ErrorKind;
use std::time::Duration;

use apollo_domain::Url;
use tokio::io::AsyncWriteExt;

use super::LocalMedia;
use super::download::{literal_ip, safe_file_name, vet_host};
use crate::dto::FetchLimits;
use crate::error::MediaError;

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
    let err = LocalMedia::open_local(inside.to_str().unwrap(), &off)
        .err()
        .unwrap();
    assert!(!err.is_transient());

    let on = FetchLimits {
        allow_local_files: true,
        local_roots: vec![root.path().to_path_buf()],
        ..FetchLimits::default()
    };
    assert!(LocalMedia::open_local(inside.to_str().unwrap(), &on).is_ok());

    // "Missing" and "exists but outside the roots" read identically.
    let missing_path = "/definitely/not/here.png";
    let outside_path = outside.path().to_str().unwrap();
    let missing = LocalMedia::open_local(missing_path, &on)
        .err()
        .unwrap()
        .to_string();
    let outside = LocalMedia::open_local(outside_path, &on)
        .err()
        .unwrap()
        .to_string();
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
        let err = LocalMedia::fetch(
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

/// `err` is one source's [`MediaError::TooLarge`], as [`LocalMedia::fetch`]
/// reports it.
fn assert_too_large(err: &MediaError) {
    let MediaError::AllSourcesFailed {
        errors, too_large, ..
    } = err
    else {
        panic!("expected AllSourcesFailed: {err}");
    };
    assert!(*too_large, "{err}");
    assert!(errors[0].contains(">: too large: "), "{err}");
    assert!(err.is_content_error() && !err.is_transient(), "{err}");
}

async fn fetch_one(main: &str, limits: &FetchLimits) -> MediaError {
    let url = Url {
        main: main.into(),
        fallback: None,
    };
    LocalMedia::fetch(&url, limits).await.err().unwrap()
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
    let media = LocalMedia::fetch(&url, &limits).await.unwrap();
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
    let media = LocalMedia::fetch(&url, &limits).await.unwrap();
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
    let err = LocalMedia::fetch(&url, &FetchLimits::default())
        .await
        .err()
        .unwrap();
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
    assert_too_large(&err);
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
    assert_too_large(&err);
    assert_redacted(&err);
}

/// How a source of [`the_size_limit_counts_unless_a_retry_could_get_the_content`]
/// answers.
#[derive(Debug, Clone, Copy)]
enum Answer {
    Works,
    TooLarge,
    NotFound,
    Unavailable,
    BadScheme,
}

impl Answer {
    async fn url(self) -> String {
        let response: &[u8] = match self {
            Answer::Works => b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok",
            Answer::TooLarge => OK_100,
            Answer::NotFound => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n",
            Answer::Unavailable => b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n",
            Answer::BadScheme => return "ftp://example.com/a.png".into(),
        };
        format!("http://127.0.0.1:{}/a.png", serve_once(response).await)
    }
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Main,
    Fallback,
    TooLarge,
    Transient,
    Permanent,
}

#[tokio::test]
async fn the_size_limit_counts_unless_a_retry_could_get_the_content() {
    use Answer::*;
    let limits = FetchLimits {
        max_download_bytes: Some(10),
        ..loopback_limits()
    };
    for (main, fallback, expected) in [
        (Works, None, Outcome::Main),
        (TooLarge, None, Outcome::TooLarge),
        (NotFound, None, Outcome::Permanent),
        (Unavailable, None, Outcome::Transient),
        (BadScheme, None, Outcome::Permanent),
        (Works, Some(TooLarge), Outcome::Main),
        (TooLarge, Some(Works), Outcome::Fallback),
        (TooLarge, Some(TooLarge), Outcome::TooLarge),
        (TooLarge, Some(NotFound), Outcome::TooLarge),
        (NotFound, Some(TooLarge), Outcome::TooLarge),
        (TooLarge, Some(BadScheme), Outcome::TooLarge),
        (BadScheme, Some(TooLarge), Outcome::TooLarge),
        (TooLarge, Some(Unavailable), Outcome::Transient),
        (Unavailable, Some(TooLarge), Outcome::Transient),
        (NotFound, Some(BadScheme), Outcome::Permanent),
    ] {
        let url = Url {
            main: main.url().await,
            fallback: match fallback {
                Some(answer) => Some(answer.url().await),
                None => None,
            },
        };
        let outcome = match LocalMedia::fetch(&url, &limits).await {
            Ok(media) if media.used_fallback() => Outcome::Fallback,
            Ok(_) => Outcome::Main,
            Err(err) => match (err.is_content_error(), err.is_transient()) {
                (true, false) => Outcome::TooLarge,
                (false, true) => Outcome::Transient,
                (false, false) => Outcome::Permanent,
                (true, true) => panic!("both a content error and transient: {err}"),
            },
        };
        assert_eq!(outcome, expected, "main {main:?}, fallback {fallback:?}");
    }
}

#[tokio::test]
async fn a_source_refused_by_policy_is_no_content_error() {
    for url in ["ftp://example.com/a.png", "http://127.0.0.1:1/a.png"] {
        let err = LocalMedia::resolve(url, &FetchLimits::default())
            .await
            .err()
            .unwrap();
        assert!(matches!(err, MediaError::Refused(_)), "{url}: {err}");
        assert!(!err.is_content_error(), "{url}: {err}");
        let err = fetch_one(url, &FetchLimits::default()).await;
        assert!(!err.is_content_error(), "{url}: {err}");
    }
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
    let err = LocalMedia::fetch(&url, &FetchLimits::default())
        .await
        .err()
        .unwrap();
    assert!(!err.is_transient());
}

thread_local! {
    /// What the next writes of downloads to their temp files fail with, the
    /// last one first. A test's runtime runs on the test's own thread, so
    /// tests don't meet here.
    static WRITE_ERRORS: RefCell<Vec<ErrorKind>> = const { RefCell::new(Vec::new()) };
}

/// The error a test planted for this write, once.
pub(super) fn injected_write_error() -> std::io::Result<()> {
    match WRITE_ERRORS.with_borrow_mut(Vec::pop) {
        Some(kind) => Err(kind.into()),
        None => Ok(()),
    }
}

const OK_2: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";

#[tokio::test]
async fn a_full_disk_during_a_download_is_kept_when_every_source_failed() {
    let refused = "ftp://example.com/a.png";
    for full_first in [true, false] {
        let served = format!("http://127.0.0.1:{}/a.png", serve_once(OK_2).await);
        let (main, fallback) = if full_first {
            (served, refused.to_string())
        } else {
            (refused.to_string(), served)
        };
        WRITE_ERRORS.set(vec![ErrorKind::StorageFull]);
        let url = Url {
            main,
            fallback: Some(fallback),
        };
        let err = LocalMedia::fetch(&url, &loopback_limits())
            .await
            .err()
            .unwrap();
        assert_eq!(err.local_fault(), Some(ErrorKind::StorageFull), "{err}");
        let text = err.to_string();
        assert!(text.contains("io error: writing \""), "{text}");
        assert!(text.contains("input.png\": no storage space"), "{text}");
        assert!(err.is_transient() && !err.is_content_error(), "{text}");
    }
}

#[tokio::test]
async fn of_two_sources_with_a_local_fault_the_first_is_kept() {
    let main = serve_once(OK_2).await;
    let fallback = serve_once(OK_2).await;
    WRITE_ERRORS.set(vec![ErrorKind::StorageFull, ErrorKind::QuotaExceeded]);
    let url = Url {
        main: format!("http://127.0.0.1:{main}/a.png"),
        fallback: Some(format!("http://127.0.0.1:{fallback}/a.png")),
    };
    let err = LocalMedia::fetch(&url, &loopback_limits())
        .await
        .err()
        .unwrap();
    assert_eq!(err.local_fault(), Some(ErrorKind::QuotaExceeded), "{err}");
}

#[tokio::test]
async fn a_missing_local_file_is_no_local_fault() {
    let root = tempfile::tempdir().unwrap();
    let limits = FetchLimits {
        allow_local_files: true,
        local_roots: vec![root.path().to_path_buf()],
        ..FetchLimits::default()
    };
    let missing = root.path().join("gone.png");
    let err = fetch_one(missing.to_str().unwrap(), &limits).await;
    assert_eq!(err.local_fault(), None, "{err}");

    // Gone between opening and reading it.
    let err = LocalMedia::adopt(missing).read_bytes().unwrap_err();
    assert!(
        matches!(
            err,
            MediaError::Io {
                kind: ErrorKind::NotFound,
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(err.local_fault(), None, "{err}");
}
