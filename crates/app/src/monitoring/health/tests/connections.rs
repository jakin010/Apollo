use std::time::Duration;

use apollo_engine::Lifecycle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::setup::{ask_new, read_to_close, spawn};
use crate::monitoring::health::Limits;
use crate::testing::{ask, closed, read_answer};

#[tokio::test]
async fn a_client_that_shuts_its_side_after_the_request_gets_the_answer() {
    let lc = Lifecycle::new();
    lc.serving();
    let addr = spawn(&lc, Limits::default()).await;
    // One that fills the server's first read (8 KiB), so it sees the
    // shutdown before it answers, as it may whenever the two come
    // together.
    let start = "GET /livez HTTP/1.1\r\nhost: test\r\nx-pad: ";
    let pad = "a".repeat(8192 - start.len() - 4);
    let full = format!("{start}{pad}\r\n\r\n");
    assert_eq!(full.len(), 8192);
    for (request, status_line) in [
        (&b"GET /readyz HTTP/1.0\r\n\r\n"[..], "HTTP/1.0 200 OK\r\n"),
        (
            &b"GET /livez HTTP/1.1\r\nhost: test\r\n\r\n"[..],
            "HTTP/1.1 200 OK\r\n",
        ),
        (full.as_bytes(), "HTTP/1.1 200 OK\r\n"),
    ] {
        // As `printf '...' | nc -N` does.
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request).await.unwrap();
        stream.shutdown().await.unwrap();
        let answer = read_to_close(&mut stream).await;
        assert!(answer.starts_with(status_line), "{answer:?}");
        assert!(answer.ends_with("\r\n\r\nok\n"), "{answer:?}");
    }
}

#[tokio::test]
async fn slow_connections_are_closed() {
    let lc = Lifecycle::new();
    let limits = Limits {
        header_read: Duration::from_millis(200),
        ..Limits::default()
    };
    let addr = spawn(&lc, limits).await;
    // Nothing sent.
    assert!(closed(TcpStream::connect(addr).await.unwrap()).await);
    // Half a request head.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(b"GET /livez HTTP/1.1\r\n").await.unwrap();
    assert!(closed(stream).await);
}

#[tokio::test]
async fn an_answer_closes_its_connection_and_frees_its_slot() {
    let lc = Lifecycle::new();
    let limits = Limits {
        connections: 1,
        ..Limits::default()
    };
    let addr = spawn(&lc, limits).await;
    // A checker that would keep its connection for the next check...
    let mut first = TcpStream::connect(addr).await.unwrap();
    let (status, head, _) = ask(&mut first, "GET", "/livez").await;
    assert_eq!(status, 200);
    assert!(head.contains("\r\nconnection: close\r\n"), "{head}");
    // ...is closed at once, long before the header timeout...
    let mut byte = [0u8; 1];
    let eof = tokio::time::timeout(Duration::from_secs(1), first.read(&mut byte)).await;
    assert!(matches!(eof, Ok(Ok(0))), "{eof:?}");
    // ...so a new connection is answered while it is still open here.
    let answer = tokio::time::timeout(Duration::from_secs(1), ask_new(addr, "GET", "/livez"))
        .await
        .expect("answered past a kept connection");
    assert_eq!((answer.0, answer.2.as_str()), (200, "ok\n"));
    drop(first);
}

#[tokio::test]
async fn connections_past_the_cap_wait_for_one_to_close() {
    let lc = Lifecycle::new();
    let limits = Limits {
        connections: 1,
        ..Limits::default()
    };
    let addr = spawn(&lc, limits).await;
    // A request in progress holds the slot...
    let mut first = TcpStream::connect(addr).await.unwrap();
    first.write_all(b"GET /livez HTTP/1.1\r\n").await.unwrap();

    // ...so the second waits while the first stays open...
    let mut second = TcpStream::connect(addr).await.unwrap();
    second
        .write_all(b"GET /livez HTTP/1.1\r\nhost: test\r\n\r\n")
        .await
        .unwrap();
    let mut byte = [0u8; 1];
    let early = tokio::time::timeout(Duration::from_millis(300), second.peek(&mut byte)).await;
    assert!(early.is_err(), "answered past the cap: {early:?}");
    // ...and is answered once it closes.
    drop(first);
    let answer = tokio::time::timeout(Duration::from_secs(1), read_answer(&mut second, false))
        .await
        .expect("answered once a slot is free");
    assert_eq!((answer.0, answer.2.as_str()), (200, "ok\n"));
}
