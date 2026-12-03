use std::time::Duration;

/// What a client asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Request {
    Status,
    Reload,
    Drain,
    Undrain,
}

/// How long the server waits for a request line before treating the client
/// as an older one that only reads.
const REQUEST_WAIT: Duration = Duration::from_millis(300);

/// The client's request line: `reload`, `drain` or `undrain`, or anything
/// else (including nothing within [`REQUEST_WAIT`]) for status.
#[cfg(unix)]
pub(super) async fn read_request(stream: &mut tokio::net::UnixStream) -> Request {
    use tokio::io::AsyncReadExt;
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
        Ok("reload") => Request::Reload,
        Ok("drain") => Request::Drain,
        Ok("undrain") => Request::Undrain,
        _ => Request::Status,
    }
}
