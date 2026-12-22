use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};

use super::WAIT;

/// An HTTP server whose downloads wait until the test answers them, so a run
/// can be held after it started, before any model is needed.
pub(super) struct Origin {
    addr: SocketAddr,
    arrivals: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Arrival>>,
}

impl Origin {
    pub(super) fn start() -> Origin {
        check_no_proxy();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = tx.clone();
                std::thread::spawn(move || serve(&stream, &tx));
            }
        });
        Origin {
            addr,
            arrivals: tokio::sync::Mutex::new(rx),
        }
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// The next download.
    pub(super) async fn next(&self, what: &str) -> Arrival {
        tokio::time::timeout(WAIT, self.arrivals.lock().await.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting until {what}"))
            .unwrap()
    }

    /// The next download, if one comes within `limit`.
    pub(super) async fn next_within(&self, limit: std::time::Duration) -> Option<Arrival> {
        tokio::time::timeout(limit, self.arrivals.lock().await.recv())
            .await
            .ok()
            .flatten()
    }
}

/// A download waiting for its answer.
pub(super) struct Arrival {
    /// The path it asked for.
    pub(super) path: String,
    reply: std::sync::mpsc::Sender<Reply>,
}

impl Arrival {
    pub(super) fn reply(self, reply: Reply) {
        let _ = self.reply.send(reply);
    }
}

pub(super) enum Reply {
    /// 200 with these bytes.
    Body(Vec<u8>),
}

/// reqwest sends downloads through a proxy from the environment, which would
/// never reach the test's origin. Checked when an origin starts, inside the
/// test, so the database is still removed.
fn check_no_proxy() {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let proxied = ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
        .into_iter()
        .any(|k| var(k).is_some());
    let bypassed = ["NO_PROXY", "no_proxy"]
        .into_iter()
        .filter_map(var)
        .any(|v| v.contains("127.0.0.1") || v.trim() == "*");
    assert!(
        !proxied || bypassed,
        "an HTTP proxy is set: add 127.0.0.1 to NO_PROXY so downloads reach the test origin"
    );
}

fn serve(stream: &TcpStream, arrivals: &tokio::sync::mpsc::UnboundedSender<Arrival>) {
    let mut reader = BufReader::new(stream);
    // The request head; the body (none for a GET) is ignored.
    let mut line = String::new();
    let mut path = None;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            // The request line: `GET /path HTTP/1.1`.
            Ok(_) if path.is_none() => {
                path = line.split_whitespace().nth(1).map(str::to_string);
            }
            Ok(_) => {}
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let arrival = Arrival {
        path: path.unwrap_or_default(),
        reply: tx,
    };
    if arrivals.send(arrival).is_err() {
        return;
    }
    // A dropped arrival (the test ended) closes the connection.
    let Ok(Reply::Body(body)) = rx.recv() else {
        return;
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(&body);
}
