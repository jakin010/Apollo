//! Helpers shared by this crate's tests.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, SqliteConfig};
use apollo_engine::lifecycle::{Engine, Lifecycle};
use apollo_engine::testing::stalled::{StallGate, Stalled};
use apollo_storage::backends::SqliteStorage;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::monitoring::health;

/// A loopback port free a moment ago: something else may take it before
/// it is bound.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Whether `e` comes from binding a port that is taken.
fn in_use(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::AddrInUse)
    })
}

/// One answer read from `stream`: the status, the head (lowercase) and,
/// unless it answers a HEAD, the body.
pub(crate) async fn read_answer(stream: &mut TcpStream, head_only: bool) -> (u16, String, String) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut byte).await.unwrap(), 1, "closed early");
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
    let status = head[9..12].parse().unwrap();
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .map_or(0, |n| n.trim().parse().unwrap());
    let mut body = vec![0; if head_only { 0 } else { length }];
    stream.read_exact(&mut body).await.unwrap();
    (status, head, String::from_utf8(body).unwrap())
}

/// `method path` over HTTP/1.1 on `stream`: the status, the head
/// (lowercase) and, unless it answers a HEAD, the body.
pub(crate) async fn ask(stream: &mut TcpStream, method: &str, path: &str) -> (u16, String, String) {
    ask_with(stream, method, path, "").await
}

/// [`ask`], with the header lines `extra`.
pub(crate) async fn ask_with(
    stream: &mut TcpStream, method: &str, path: &str, extra: &str,
) -> (u16, String, String) {
    let request = format!("{method} {path} HTTP/1.1\r\nhost: test\r\n{extra}\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    read_answer(stream, method == "HEAD").await
}

/// GET `path` on a new connection: the status and the body.
pub(crate) async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let (status, head, body) = ask(&mut stream, "GET", path).await;
    assert_plain(&head);
    (status, body)
}

/// Every answer: plain text that no cache keeps.
pub(crate) fn assert_plain(head: &str) {
    assert!(
        head.contains("\r\ncontent-type: text/plain; charset=utf-8\r\n"),
        "{head}"
    );
    assert!(head.contains("\r\ncache-control: no-store\r\n"), "{head}");
}

/// Whether the server closed `stream` without an answer (EOF or a
/// reset) within a second.
pub(crate) async fn closed(mut stream: TcpStream) -> bool {
    let mut buf = [0u8; 64];
    match tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf)).await {
        Ok(Ok(n)) => n == 0,
        Ok(Err(e)) => e.kind() == io::ErrorKind::ConnectionReset,
        Err(_) => false,
    }
}

/// Far less than the forever a probe would take if it waited on a store
/// that never answers, and more than a busy test machine can delay one.
pub(crate) const PROMPT: Duration = Duration::from_secs(1);

/// An engine on a SQLite database in `dir`, with its cache there too,
/// following `lc`, through a store that counts its calls; with `stall`,
/// every storage call waits.
pub(crate) async fn engine_in(
    dir: &tempfile::TempDir, lc: &Lifecycle, stall: bool,
) -> (Engine, StallGate) {
    let toml = format!(
        "[app]\ncache_dir = \"{}\"\n[database.sqlite]\npath = \"{}\"\n",
        dir.path().display(),
        dir.path().join("apollo.db").display()
    );
    let config = toml.parse::<Config>().unwrap();
    let storage = apollo_storage::store::open(&config.database).await.unwrap();
    let (stalled, gate) = Stalled::new(storage);
    if stall {
        gate.shut();
    }
    let engine = apollo_engine::testing::offline_engine::offline_engine_with_lifecycle(
        Arc::new(config),
        Arc::new(stalled),
        None,
        "n".into(),
        lc.clone(),
    )
    .unwrap();
    assert_in(&engine, dir);
    (engine, gate)
}

/// That `engine` stages its uploads under `dir`, never in the user's own
/// cache directory (which `recover` sweeps).
pub(crate) fn assert_in(engine: &Engine, dir: &tempfile::TempDir) {
    let uploads = engine.upload_dir();
    assert!(uploads.starts_with(dir.path()), "{}", uploads.display());
}

/// `[health]` on loopback with the lines `extra` (such as `allow`), as
/// the config gives it. Port 0: each start binds a port of its own.
pub(crate) fn health_config(extra: &str) -> Config {
    let toml = format!("[health]\nenabled = true\nendpoint = \"127.0.0.1\"\nport = 0\n{extra}");
    toml.parse::<Config>().unwrap()
}

/// [`health::start`] with [`health_config`]`(extra)`: the health address.
pub(crate) async fn start_health(extra: &str, lc: &Lifecycle) -> SocketAddr {
    let bound = health::start(&health_config(extra), lc).await.unwrap();
    bound.expect("[health] is on").local
}

/// [`health::start`] with [`health_config`]`(extra)` and the HAProxy agent on a
/// free port: the health and agent addresses. Tried again while the port
/// picked for the agent is taken by the time it is bound.
pub(crate) async fn start_with_agent(extra: &str, lc: &Lifecycle) -> (SocketAddr, SocketAddr) {
    for _ in 0..20 {
        let port = free_port();
        let config = health_config(&format!("{extra}agent_port = {port}\n"));
        match health::start(&config, lc).await {
            Ok(bound) => {
                let health = bound.expect("[health] is on").local;
                return (health, SocketAddr::new(health.ip(), port));
            }
            Err(e) if in_use(&e) => continue,
            Err(e) => panic!("{e:#}"),
        }
    }
    panic!("no free port for the agent");
}

/// A migrated SQLite database in `dir`, used as a shared one (its auth
/// methods are those of every backend).
pub(crate) async fn db_in(dir: &Path) -> SqliteStorage {
    let store = SqliteStorage::connect(&SqliteConfig {
        path: dir.join("db.sqlite").to_string_lossy().into_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    store.migrate().await.unwrap();
    store
}
