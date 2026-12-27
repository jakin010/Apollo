//! SurrealDB going away and coming back. Opening the store fails with
//! `StorageError::Timeout` after `[database].timeout` instead of hanging. A
//! call made meanwhile waits, and goes through once the server is back:
//! background work relies on that, so none of its writes is dropped. (Clients'
//! calls get the limit in the engine.)
//!
//! Runs on a scratch database whose config is pointed at a proxy in the test
//! that can hold or cut the traffic to the `ws://` server of
//! `APOLLO_TEST_SURREAL_URL`. Skipped without one, unless
//! `APOLLO_TEST_REQUIRE_SURREAL` is set.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use apollo_config::{Backend, DatabaseConfig};
use apollo_domain::task::{Input, RunProfile, Task, TaskKind, Url};
use apollo_storage::StorageError;
use apollo_storage::dto::TaskInput;
use apollo_storage::testing::{StorageTestExt, SurrealScratch};

/// The time limit the test runs with.
const LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Pass the traffic through.
    Forward,
    /// Hold it, keeping the connections open: a host that vanished without
    /// closing them.
    Hold,
    /// Pass on what the client sends; the server's next answer is dropped, and
    /// with it the server is down (`Cut`).
    LoseAnswer,
    /// Close the connections and refuse new ones: a server that's down.
    Cut,
}

/// A TCP proxy to the server, whose traffic the test can hold or cut.
struct Proxy {
    addr: SocketAddr,
    mode: Arc<watch::Sender<Mode>>,
    refused: Arc<AtomicUsize>,
}

impl Proxy {
    async fn start(upstream: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mode = Arc::new(watch::channel(Mode::Forward).0);
        let refused = Arc::new(AtomicUsize::new(0));
        let (modes, refusals) = (mode.clone(), refused.clone());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                if *modes.borrow() == Mode::Cut {
                    refusals.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                tokio::spawn(relay(client, upstream.clone(), Arc::clone(&modes)));
            }
        });
        Self {
            addr,
            mode,
            refused,
        }
    }

    fn set(&self, mode: Mode) {
        self.mode.send_replace(mode);
    }

    /// Wait until the client has tried to reconnect and been refused, so the
    /// SDK is in its reconnect loop.
    async fn wait_refused(&self) {
        let start = self.refused.load(Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.refused.load(Ordering::SeqCst) == start {
            assert!(
                Instant::now() < deadline,
                "the client never tried to reconnect"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Pass one connection through until either side closes or the mode is `Cut`.
async fn relay(client: TcpStream, upstream: String, mode: Arc<watch::Sender<Mode>>) {
    let Ok(server) = TcpStream::connect(&upstream).await else {
        return;
    };
    let (client_read, client_write) = client.into_split();
    let (server_read, server_write) = server.into_split();
    tokio::select! {
        _ = pump(client_read, server_write, mode.subscribe(), None) => {}
        _ = pump(server_read, client_write, mode.subscribe(), Some(&mode)) => {}
    }
}

/// Copy `from` to `to`, holding the bytes while the mode is `Hold`. With
/// `answers`, the mode's sender, `from` is the server.
async fn pump(
    mut from: OwnedReadHalf, mut to: OwnedWriteHalf, mut mode: watch::Receiver<Mode>,
    answers: Option<&watch::Sender<Mode>>,
) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if !open(&mut mode).await {
            return;
        }
        tokio::select! {
            read = from.read(&mut buf) => {
                let n = match read {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                if let Some(mode) = answers
                    && *mode.borrow() == Mode::LoseAnswer
                {
                    mode.send_replace(Mode::Cut);
                    return;
                }
                if !open(&mut mode).await || to.write_all(&buf[..n]).await.is_err() {
                    return;
                }
            }
            // A change of mode: check it again.
            _ = mode.changed() => {}
        }
    }
}

/// Wait while the mode is `Hold`: false on `Cut`, else true.
async fn open(mode: &mut watch::Receiver<Mode>) -> bool {
    loop {
        match *mode.borrow_and_update() {
            Mode::Forward | Mode::LoseAnswer => return true,
            Mode::Cut => return false,
            Mode::Hold => {}
        }
        if mode.changed().await.is_err() {
            return false;
        }
    }
}

/// `call`'s result and how long it took. Fails the test if `call` is still
/// waiting long after `within`.
async fn timed<T>(within: Duration, call: impl Future<Output = T>) -> (T, Duration) {
    let start = Instant::now();
    let out = tokio::time::timeout(within * 5, call)
        .await
        .expect("still waiting long after it should have finished");
    (out, start.elapsed())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_times_out_and_calls_wait_out_an_outage() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            let mut surrealdb = scratch.config();
            // The proxy passes plain TCP, so a TLS certificate wouldn't match it.
            let Some(upstream) = surrealdb.url.strip_prefix("ws://") else {
                eprintln!("skipping: the outage test needs a ws:// APOLLO_TEST_SURREAL_URL");
                return;
            };
            let upstream = upstream.split('/').next().unwrap().to_string();
            let proxy = Proxy::start(upstream).await;
            surrealdb.url = format!("ws://{}", proxy.addr);
            let config = DatabaseConfig {
                backend: Backend::Surrealdb,
                surrealdb: Some(surrealdb),
                timeout: LIMIT.as_secs() as u32,
                ..Default::default()
            };

            // A host that accepts the connection but never answers.
            proxy.set(Mode::Hold);
            let (out, took) = timed(LIMIT, apollo_storage::store::open(&config)).await;
            assert!(
                matches!(out, Err(StorageError::Timeout(LIMIT))),
                "opening against a silent server: expected a timeout, got {:?}",
                out.err()
            );
            assert!(
                took >= LIMIT && took < LIMIT * 3,
                "timed out after {took:?}, for a {LIMIT:?} limit"
            );

            proxy.set(Mode::Forward);
            let store = apollo_storage::store::open(&config).await.unwrap();
            assert!(store.get_task("absent").await.unwrap().is_none());

            // A server that's down: the SDK keeps trying to reconnect
            // meanwhile, and a call waits for it rather than failing.
            proxy.set(Mode::Cut);
            proxy.wait_refused().await;
            let task = Task::new(
                "outage-task",
                TaskKind::Classify,
                "rev-1",
                RunProfile::Normal,
                None,
            );
            let input = TaskInput::new(Input::Image(Url {
                main: "http://x/a.jpg".into(),
                fallback: None,
            }));
            let write = tokio::spawn({
                let (store, task, input) = (store.clone(), task.clone(), input.clone());
                async move { store.plant_task(&task, &input, None, None, None).await }
            });
            tokio::time::sleep(LIMIT * 2).await;
            assert!(!write.is_finished(), "the write didn't wait for the server");
            // Once it's back the SDK reconnects, signs in again, and the write
            // goes through.
            proxy.set(Mode::Forward);
            let (out, _) = timed(Duration::from_secs(5), write).await;
            out.unwrap()
                .expect("the write went through once the server was back");
            let stored = store.get_task(&task.id).await.unwrap();
            assert_eq!(stored.map(|t| t.id), Some(task.id.clone()));
            assert_eq!(store.task_input(&task.id).await.unwrap(), Some(input));
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_stored_without_an_answer_is_told_from_one_that_was_refused() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            let mut surrealdb = scratch.config();
            let Some(upstream) = surrealdb.url.strip_prefix("ws://") else {
                eprintln!("skipping: the outage test needs a ws:// APOLLO_TEST_SURREAL_URL");
                return;
            };
            let upstream = upstream.split('/').next().unwrap().to_string();
            let proxy = Proxy::start(upstream).await;
            // Over HTTP a call fails while the server is down, so the look for
            // the task after the lost answer does too.
            surrealdb.url = format!("http://{}", proxy.addr);
            let config = DatabaseConfig {
                backend: Backend::Surrealdb,
                surrealdb: Some(surrealdb),
                ..Default::default()
            };
            let store = apollo_storage::store::open(&config).await.unwrap();
            let task =
                |id: &str| Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
            let input = TaskInput::new(Input::Text("a text".into()));

            proxy.set(Mode::LoseAnswer);
            let landed = task("landed");
            let stored = store.plant_task(&landed, &input, None, None, None);
            let (lost, _) = timed(Duration::from_secs(5), stored).await;
            assert!(matches!(lost, Err(StorageError::Unanswered(_))), "{lost:?}");
            proxy.set(Mode::Forward);
            assert!(store.get_task("landed").await.unwrap().is_some());

            // Refused by a server that answers.
            let again = store.plant_task(&landed, &input, None, None, None).await;
            assert!(
                matches!(again, Err(StorageError::TaskExists(_))),
                "{again:?}"
            );
            let other = task("other");
            let stored = store.plant_task(&other, &input, None, None, None);
            stored.await.unwrap();
        })
        .await;
}
