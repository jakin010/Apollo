use std::net::SocketAddr;
use std::time::Duration;

use apollo_engine::Engine;
use apollo_proto::legacy::ClassifyRequest;
use tokio::io::AsyncWriteExt;

use crate::auth::AuthInterceptor;
use crate::serve::Health;
use crate::serve::aging::Aging;
use crate::serve::serve::serve_aging;
use crate::testing::{
    NSFW, Served, classify_data, ends_within, fixture, fixture_with, held_upload, serve_stoppable,
    staged, stored_task,
};

/// [`serve_stoppable`] with no drain timeout and connections aging as
/// `aging` says.
async fn serve_aged(engine: &Engine, aging: Aging) -> (String, SocketAddr, Served) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let health = Health::new(engine.lifecycle()).await;
    let serve = serve_aging(
        engine.clone(),
        listener,
        health,
        AuthInterceptor::disabled(),
        None,
        Some(aging),
    );
    let lc = engine.lifecycle().clone();
    let stopped = async move { crate::serve_until_stopped(serve, &lc, || Duration::ZERO).await };
    (format!("http://{addr}"), addr, tokio::spawn(stopped))
}

/// A bare HTTP/2 client connection, to see the frames the server sends.
struct H2(tokio::net::TcpStream);

/// A frame from the server: type, flags, stream and payload.
#[derive(Debug)]
struct Frame {
    kind: u8,
    flags: u8,
    stream: u32,
    payload: Vec<u8>,
}

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const GOAWAY: u8 = 7;
const END_STREAM: u8 = 1;

impl H2 {
    async fn open(addr: SocketAddr) -> Self {
        let mut io = tokio::net::TcpStream::connect(addr).await.unwrap();
        io.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
            .await
            .unwrap();
        let mut h2 = Self(io);
        h2.send(4, 0, 0, &[]).await.unwrap(); // SETTINGS
        h2
    }

    async fn send(
        &mut self, kind: u8, flags: u8, stream: u32, payload: &[u8],
    ) -> std::io::Result<()> {
        let mut frame = (payload.len() as u32).to_be_bytes()[1..].to_vec();
        frame.extend([kind, flags]);
        frame.extend(stream.to_be_bytes());
        frame.extend(payload);
        self.0.write_all(&frame).await
    }

    /// Call `path` with `message` on stream `id`, as a gRPC client does.
    async fn call(&mut self, id: u32, path: &str, message: &impl prost::Message) {
        let mut block = Vec::new();
        for (name, value) in [
            (":method", "POST"),
            (":scheme", "http"),
            (":path", path),
            (":authority", "apollo"),
            ("content-type", "application/grpc"),
            ("te", "trailers"),
        ] {
            // A literal field with a new name, not indexed (RFC 7541 6.2.2).
            block.push(0);
            block.push(name.len() as u8);
            block.extend(name.as_bytes());
            block.push(value.len() as u8);
            block.extend(value.as_bytes());
        }
        self.send(HEADERS, 0x4, id, &block).await.unwrap(); // END_HEADERS
        let body = message.encode_to_vec();
        let mut data = vec![0];
        data.extend((body.len() as u32).to_be_bytes());
        data.extend(body);
        self.send(DATA, END_STREAM, id, &data).await.unwrap();
    }

    /// The next frame, answering SETTINGS and PING and skipping their
    /// acks and window updates; `None` once the connection ends.
    async fn next(&mut self) -> Option<Frame> {
        use tokio::io::AsyncReadExt;
        loop {
            let mut head = [0u8; 9];
            self.0.read_exact(&mut head).await.ok()?;
            let len = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
            let mut payload = vec![0; len];
            self.0.read_exact(&mut payload).await.ok()?;
            let (kind, flags) = (head[3], head[4]);
            let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
            let ack = flags & 1 == 1;
            match kind {
                4 if !ack => {
                    let _ = self.send(4, 1, 0, &[]).await;
                }
                6 if !ack => {
                    let _ = self.send(6, 1, 0, &payload).await;
                }
                4 | 6 | 8 => {}
                _ => {
                    return Some(Frame {
                        kind,
                        flags,
                        stream,
                        payload,
                    });
                }
            }
        }
    }
}

/// The error code of a GOAWAY frame.
fn goaway_code(frame: &Frame) -> u32 {
    assert_eq!(frame.kind, GOAWAY, "{frame:?}");
    u32::from_be_bytes(frame.payload[4..8].try_into().unwrap())
}

#[tokio::test]
async fn a_connection_older_than_the_age_gets_goaway() {
    let f = fixture_with("[app]\nmax_connection_age_secs = 1\n").await;
    let (url, addr, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
    let opened = std::time::Instant::now();
    let mut h2 = H2::open(addr).await;
    let first = tokio::time::timeout(Duration::from_secs(3), h2.next())
        .await
        .expect("told to finish in time")
        .expect("before the connection ends");
    let at = opened.elapsed();
    assert_eq!(goaway_code(&first), 0, "NO_ERROR");
    // 1 s, give or take 10%.
    assert!(at >= Duration::from_millis(850), "{at:?}");
    // With nothing open on it, it then closes.
    let end = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = h2.next().await {
            assert_eq!(frame.kind, GOAWAY, "{frame:?}");
        }
    });
    end.await.expect("closed after the GOAWAY");

    // A client reconnects by itself, and the server keeps serving.
    f.storage
        .create_task(&stored_task("t", None), None, None)
        .await
        .unwrap();
    let client = apollo_client::Client::connect(url).await.unwrap();
    assert_eq!(client.get_task("t").await.unwrap().id, "t");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(client.get_task("t").await.unwrap().id, "t");
    assert!(!served.is_finished());
    f.engine.lifecycle().drain();
    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn a_call_open_at_the_age_finishes_before_the_connection_closes() {
    let f = fixture().await;
    let mut earlier = stored_task("earlier", None);
    earlier.request_id = Some("r".into());
    f.storage.create_task(&earlier, None, None).await.unwrap();
    let aging = Aging {
        age: Duration::from_millis(300),
        grace: Duration::from_secs(5),
    };
    let (_, addr, served) = serve_aged(&f.engine, aging).await;
    let mut h2 = H2::open(addr).await;
    let started = std::time::Instant::now();
    // Waits 1 s for a task that doesn't finish, then returns it.
    let request = ClassifyRequest {
        wait_seconds: 1,
        ..classify_data(&["m"], "r")
    };
    h2.call(1, "/apollo.legacy.v1.Inference/Classify", &request)
        .await;

    let mut frames = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = h2.next().await {
            frames.push((started.elapsed(), frame));
        }
    });
    closed
        .await
        .expect("the connection closes once the call ends");
    // The GOAWAY comes first, at the age, and lets the call finish.
    let (at, goaway) = &frames[0];
    assert_eq!(goaway_code(goaway), 0);
    assert!(*at < Duration::from_millis(900), "{at:?}");
    let answer = frames
        .iter()
        .find(|(_, f)| f.kind == DATA && f.stream == 1)
        .expect("an answer");
    assert!(answer.0 >= Duration::from_secs(1), "{:?}", answer.0);
    let task =
        <apollo_proto::legacy::Task as prost::Message>::decode(&answer.1.payload[5..]).unwrap();
    assert_eq!(task.id, "earlier");
    let (_, last) = frames.iter().rfind(|(_, f)| f.stream == 1).unwrap();
    assert_eq!(
        (last.kind, last.flags & END_STREAM),
        (HEADERS, END_STREAM),
        "the call ends with its trailers"
    );

    f.engine.lifecycle().drain();
    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn a_call_still_open_after_the_grace_is_cut() {
    let f = fixture_with(NSFW).await;
    f.storage
        .create_task(&stored_task("t", None), None, None)
        .await
        .unwrap();
    let aging = Aging {
        age: Duration::from_millis(300),
        grace: Duration::from_millis(500),
    };
    let (url, _, served) = serve_aged(&f.engine, aging).await;
    let started = std::time::Instant::now();
    let upload = held_upload(apollo_client::Client::connect(url.clone()).await.unwrap());
    staged(&f.engine, 1).await;

    let cut = tokio::time::timeout(Duration::from_secs(2), upload)
        .await
        .expect("the upload is cut")
        .unwrap();
    assert!(cut.is_err(), "{cut:?}");
    // At the age (within 10%) plus the grace.
    assert!(
        started.elapsed() >= Duration::from_millis(750),
        "{:?}",
        started.elapsed()
    );
    // Its handler ended too, and removed what it staged.
    staged(&f.engine, 0).await;
    // The server goes on serving.
    assert!(!served.is_finished());
    let fresh = apollo_client::Client::connect(url).await.unwrap();
    assert_eq!(fresh.get_task("t").await.unwrap().id, "t");

    f.engine.lifecycle().drain();
    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn with_connection_age_a_stop_still_closes_the_port_and_waits() {
    let f = fixture_with(NSFW).await;
    let aging = Aging {
        age: Duration::from_secs(60),
        grace: Duration::from_secs(300),
    };
    let (url, addr, served) = serve_aged(&f.engine, aging).await;
    let idle = H2::open(addr).await;
    let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
    staged(&f.engine, 1).await;

    let lc = f.engine.lifecycle();
    lc.drain();
    lc.stopping();
    let stopped = std::time::Instant::now();
    loop {
        match tokio::net::TcpStream::connect(addr).await {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => break,
            outcome => {
                assert!(
                    stopped.elapsed() < Duration::from_secs(1),
                    "still not refused: {outcome:?}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
    // Every open connection is told to finish at once.
    let mut idle = idle;
    let first = tokio::time::timeout(Duration::from_secs(1), idle.next())
        .await
        .expect("told to finish at the stop")
        .expect("before the connection ends");
    assert_eq!(goaway_code(&first), 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!served.is_finished(), "still waiting for the upload");

    lc.force();
    ends_within(served, Duration::from_secs(1)).await;
    let cut = tokio::time::timeout(Duration::from_secs(1), upload)
        .await
        .expect("the upload is cut")
        .unwrap();
    assert!(cut.is_err(), "{cut:?}");
}
