use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_engine::Lifecycle;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

use crate::monitoring::allow::Guard;
use crate::monitoring::health::Limits;
use crate::monitoring::health::listener::serve;
use crate::testing::{ask, ask_with, assert_plain};

/// Serve the probes for `lc` on a loopback port, to everyone.
pub(super) async fn spawn(lc: &Lifecycle, limits: Limits) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let guard = Guard::new(
        "health",
        "[health].allow",
        addr,
        Arc::new(|| None),
        Arc::new(|_| {}),
    );
    tokio::spawn(serve(listener, guard, lc.clone(), limits));
    addr
}

/// GET `path` with the header lines `extra` on a new connection: the
/// status, the head (lowercase) and the body.
pub(super) async fn fetch(addr: SocketAddr, path: &str, extra: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    ask_with(&mut stream, "GET", path, extra).await
}

/// GET `path`: the status, the plain-text body, and whether it says
/// degraded in `x-envoy-degraded`.
pub(super) async fn probe(addr: SocketAddr, path: &str) -> (u16, String, bool) {
    let (status, head, body) = fetch(addr, path, "").await;
    assert_plain(&head);
    (status, body, head.contains("\r\nx-envoy-degraded: 1\r\n"))
}

/// GET `path` from `addr`, answered as JSON: the status and the body.
pub(super) async fn json_at(addr: SocketAddr, path: &str) -> (u16, Value) {
    let (status, head, body) = fetch(addr, path, "").await;
    assert!(
        head.contains("\r\ncontent-type: application/json\r\n"),
        "{head}"
    );
    assert!(head.contains("\r\ncache-control: no-store\r\n"), "{head}");
    (status, serde_json::from_str(&body).unwrap())
}

/// When the database last answered: `secs` ago.
pub(super) fn ago(secs: u64) -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(secs))
        .unwrap()
}

/// `method path` over HTTP/1.1 on a new connection.
pub(super) async fn ask_new(addr: SocketAddr, method: &str, path: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    ask(&mut stream, method, path).await
}

/// Everything the server sends on `stream` up to its close, within a
/// second.
pub(super) async fn read_to_close(stream: &mut TcpStream) -> String {
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(1), stream.read_to_string(&mut answer))
        .await
        .expect("closed after the answer")
        .unwrap();
    answer
}
