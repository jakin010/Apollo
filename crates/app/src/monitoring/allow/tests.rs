use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use apollo_config::Allowlist;
use axum::Router;
use axum::extract::connect_info::MockConnectInfo;
use axum::routing::get;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::guard::{CountHook, Rules};
use super::refusal_log::{LATEST, MAX_LINES, MAX_SOURCES, RefusalLog};
use super::{Bound, Guard, Guarded, PeerAddr, Published};
use crate::testing::{ask, closed};

fn list(entries: &[&str]) -> Option<Arc<Allowlist>> {
    let entries: Vec<String> = entries
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    Some(Arc::new(Allowlist::parse(&entries).unwrap()))
}

fn fixed(list: Option<Arc<Allowlist>>) -> Rules {
    Arc::new(move || list.clone())
}

fn app() -> Router {
    Router::new().route("/metrics", get(|| async { "ok" }))
}

/// Serve [`app`] on `listener` with `rules`: its address, and the
/// refusals counted.
async fn server(listener: TcpListener, rules: Rules) -> (SocketAddr, Arc<AtomicUsize>) {
    let local = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    let hook: CountHook = Arc::new(move |listener| {
        assert_eq!(listener, "metrics");
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let guard = Guard::new("metrics", "[metrics].allow", local, rules, hook);
    tokio::spawn(Guarded::new(listener, guard).serve(app()));
    (local, count)
}

/// Whether the server closed `stream` without answering a request (EOF or
/// a reset) within a second.
async fn refused(mut stream: TcpStream) -> bool {
    let _ = stream
        .write_all(b"GET /metrics HTTP/1.1\r\nhost: test\r\n\r\n")
        .await;
    closed(stream).await
}

#[tokio::test]
async fn a_peer_not_in_the_list_is_reset_at_accept() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (addr, count) = server(listener, fixed(list(&["192.0.2.0/24"]))).await;
    assert!(refused(TcpStream::connect(addr).await.unwrap()).await);
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_listed_peer_is_served() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bound = Bound::of(&listener).unwrap();
    let allow = list(&["127.0.0.1"]);
    assert_eq!(
        bound
            .check("metrics.allow", allow.as_deref().unwrap())
            .unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        bound.describe("metrics", allow.as_deref()),
        format!("metrics {} allows 127.0.0.1", bound.local)
    );
    assert_eq!(
        bound.describe("metrics", None),
        format!("metrics {} allows everyone", bound.local)
    );
    let (addr, count) = server(listener, fixed(allow)).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let (status, _, body) = ask(&mut stream, "GET", "/metrics").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_dual_stack_socket_names_the_loopback_address_it_refuses() {
    let bound = Bound {
        local: "[::]:9464".parse().unwrap(),
        only_v6: false,
    };
    assert_eq!(
        bound.describe("metrics", list(&["::1", "10.0.0.0/8"]).as_deref()),
        "metrics [::]:9464 allows ::1, 10.0.0.0/8 (127.0.0.1 refused)"
    );
    assert_eq!(
        bound.describe("metrics", list(&["127.0.0.1"]).as_deref()),
        "metrics [::]:9464 allows 127.0.0.1 (::1 refused)"
    );
    assert_eq!(
        bound.describe("metrics", list(&["10.0.0.0/8"]).as_deref()),
        "metrics [::]:9464 allows 10.0.0.0/8 (loopback refused)"
    );
    assert_eq!(
        bound.describe("metrics", list(&["127.0.0.1", "::1"]).as_deref()),
        "metrics [::]:9464 allows 127.0.0.1, ::1"
    );
}

#[tokio::test]
async fn a_reload_that_drops_a_peer_closes_its_open_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tx, rx) = watch::channel(Published {
        generation: 1,
        metrics: list(&["127.0.0.1"]),
    });
    let (addr, count) = server(listener, Published::metrics_rules(rx)).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    assert_eq!(ask(&mut stream, "GET", "/metrics").await.0, 200);

    let next = Published {
        generation: 2,
        metrics: list(&["192.0.2.0/24"]),
    };
    assert!(next.publish(&tx));
    // The same keep-alive connection: 403, then closed.
    let (status, head, _) = ask(&mut stream, "GET", "/metrics").await;
    assert_eq!(status, 403);
    assert!(head.contains("\r\nconnection: close\r\n"), "{head}");
    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf)).await;
    assert!(matches!(read, Ok(Ok(0))), "{read:?}");
    // A new connection is refused at accept.
    assert!(refused(TcpStream::connect(addr).await.unwrap()).await);
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_ipv4_peer_of_a_dual_stack_socket_matches_as_ipv4() {
    let Ok(listener) = TcpListener::bind("[::]:0").await else {
        eprintln!("skipped: no IPv6");
        return;
    };
    let bound = Bound::of(&listener).unwrap();
    if bound.only_v6 {
        eprintln!("skipped: IPv6 sockets here refuse IPv4 peers");
        return;
    }
    let (addr, _) = server(listener, fixed(list(&["127.0.0.1"]))).await;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, addr.port()))
        .await
        .unwrap();
    assert_eq!(ask(&mut stream, "GET", "/metrics").await.0, 200);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn another_loopback_source_is_not_127_0_0_1() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (addr, count) = server(listener, fixed(list(&["127.0.0.1"]))).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
    let stream = socket.connect(addr).await.unwrap();
    assert!(refused(stream).await);
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn every_path_answers_403_to_a_peer_not_in_the_list() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hook: CountHook = Arc::new(|_| {});
    let guard = Guard::new(
        "metrics",
        "[metrics].allow",
        addr,
        fixed(list(&["127.0.0.1"])),
        hook,
    );
    let peer = PeerAddr("192.0.2.7:1".parse().unwrap());
    let router = guard.layer(app()).layer(MockConnectInfo(peer));
    tokio::spawn(async move { axum::serve(listener, router).await });
    for path in ["/metrics", "/nope"] {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let (status, head, _) = ask(&mut stream, "GET", path).await;
        assert_eq!(status, 403, "{path}");
        assert!(head.contains("\r\nconnection: close\r\n"), "{head}");
    }
}

#[test]
fn the_refusal_log_is_bounded() {
    let local: SocketAddr = "0.0.0.0:9464".parse().unwrap();
    let t0 = Instant::now();
    let mut log = RefusalLog::new("metrics", local, "[metrics].allow", t0);
    let a: IpAddr = "192.0.2.7".parse().unwrap();
    let line = log.refused(a, t0).expect("the first refusal is logged");
    assert_eq!(
        line,
        "refused 192.0.2.7 on the metrics port 0.0.0.0:9464 (not in [metrics].allow)"
    );
    assert_eq!(log.refused(a, t0 + Duration::from_secs(30)), None);
    // A mapped peer is the same source.
    assert_eq!(log.refused("::ffff:192.0.2.7".parse().unwrap(), t0), None);
    // One /64 is one source.
    assert!(log.refused("2001:db8::1".parse().unwrap(), t0).is_some());
    assert_eq!(log.refused("2001:db8::2".parse().unwrap(), t0), None);
    assert_eq!(
        log.summary().as_deref(),
        Some(
            "refused 3 connections from 2 sources on the metrics port 0.0.0.0:9464 \
             (not in [metrics].allow); latest: 192.0.2.7, 2001:db8::2"
        )
    );
    assert_eq!(log.summary(), None);
    assert!(log.refused(a, t0 + Duration::from_secs(61)).is_some());

    // 10,000 sources over 100 minutes: at most 10 lines a minute, and the
    // memory stays bounded.
    let mut lines = 0;
    for i in 0..10_000u32 {
        let minute = t0 + Duration::from_secs(180 + 60 * u64::from(i / 100));
        let peer = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i));
        lines += usize::from(log.refused(peer, minute).is_some());
        assert!(log.logged.len() <= MAX_SOURCES);
        assert!(log.skipped_sources.len() <= MAX_SOURCES);
        assert!(log.latest.len() <= LATEST);
    }
    assert_eq!(lines, 100 * MAX_LINES);
    let summary = log.summary().unwrap();
    assert!(
        summary.starts_with("refused 9000 connections from 256 or more sources"),
        "{summary}"
    );
}

#[test]
fn an_older_generation_never_replaces_a_newer_one() {
    let (tx, rx) = watch::channel(Published {
        generation: 1,
        metrics: None,
    });
    let third = Published {
        generation: 3,
        metrics: list(&["10.0.0.0/8"]),
    };
    assert!(third.publish(&tx));
    let second = Published {
        generation: 2,
        metrics: None,
    };
    assert!(!second.publish(&tx));
    assert_eq!(rx.borrow().generation, 3);
    assert!(rx.borrow().metrics.is_some());
}
