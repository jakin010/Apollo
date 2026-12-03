use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;

/// What a client asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Request {
    Status,
    Reload,
    Drain,
    Undrain,
}

/// How long the server waits for a request line before treating the client
/// as an older one that only reads.
const REQUEST_WAIT: Duration = Duration::from_millis(300);

impl Request {
    /// The client's request line: `reload`, `drain` or `undrain`, or anything
    /// else (including nothing within [`REQUEST_WAIT`]) for status.
    pub(super) async fn read(stream: &mut UnixStream) -> Self {
        let mut buf = [0u8; 64];
        let mut len = 0;
        let read = async {
            while len < buf.len() {
                match stream.read(&mut buf[len..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        len += n;
                        if buf[..len].contains(&b'\n') {
                            break;
                        }
                    }
                }
            }
        };
        let _ = tokio::time::timeout(REQUEST_WAIT, read).await;
        match std::str::from_utf8(&buf[..len]).map(str::trim) {
            Ok("reload") => Self::Reload,
            Ok("drain") => Self::Drain,
            Ok("undrain") => Self::Undrain,
            _ => Self::Status,
        }
    }

    /// The line a client sends for it.
    pub(super) fn line(self) -> &'static [u8] {
        match self {
            Self::Status => b"status\n",
            Self::Reload => b"reload\n",
            Self::Drain => b"drain\n",
            Self::Undrain => b"undrain\n",
        }
    }
}
