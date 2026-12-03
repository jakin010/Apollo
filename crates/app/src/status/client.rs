use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use anyhow::{Context, anyhow};

use super::dto::Reply;
use super::{DrainOutcome, ReloadOutcome, Request, SocketPath, StatusReport};

/// Asks the running server on its status socket.
pub(crate) struct Client {
    /// Where to look for the socket, in order.
    paths: Vec<SocketPath>,
}

impl Client {
    pub(crate) fn new(paths: Vec<SocketPath>) -> Self {
        Self { paths }
    }

    /// Looks for the status socket in the state directory, then at
    /// `$XDG_RUNTIME_DIR/apollo/apollo.sock` when the client has a runtime
    /// directory. A server binds the second when the state directory can't
    /// hold a socket (see [`BoundSocket::bind`](super::BoundSocket::bind)), as
    /// did earlier builds whenever the server had `$XDG_RUNTIME_DIR`.
    pub(crate) fn local() -> anyhow::Result<Self> {
        Ok(Self::new(SocketPath::candidates(
            &crate::daemon::state_dir()?,
            dirs::runtime_dir().as_deref(),
        )))
    }

    /// The first of its paths a server answers on, with the PID it reports
    /// (`None` when it gives no status).
    pub(crate) fn answering(&self) -> Option<(SocketPath, Option<u32>)> {
        let path = self
            .paths
            .iter()
            .find(|path| UnixStream::connect(path).is_ok())?;
        let pid = Self::new(vec![path.clone()])
            .status()
            .ok()
            .map(|report| report.pid);
        Some((path.clone(), pid))
    }

    /// Connect to the first of its paths a server listens on. A path too long for
    /// a socket, a socket that is missing, or one that nothing listens on (left
    /// by a crash) moves on to the next; any other error stops there. When none
    /// answers, the error is the first path's.
    fn connect(&self) -> anyhow::Result<UnixStream> {
        let mut first: Option<anyhow::Error> = None;
        for path in &self.paths {
            if let Err(e) = path.check_len() {
                first.get_or_insert(e);
                continue;
            }
            match UnixStream::connect(path) {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    let next =
                        matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused);
                    if first.is_none() {
                        first = Some(
                            anyhow::Error::new(e)
                                .context(format!("connecting to {}", path.display())),
                        );
                    }
                    if !next {
                        break;
                    }
                }
            }
        }
        Err(first.unwrap_or_else(|| anyhow!("no status socket to connect to")))
    }

    /// Send `request` to the server listening on the first of its paths that
    /// answers (see [`Self::connect`]) and read its reply.
    fn exchange(&self, request: Request, timeout: Duration) -> anyhow::Result<Reply> {
        let mut stream = self.connect()?;
        stream.set_read_timeout(Some(timeout))?;
        stream
            .write_all(request.line())
            .context("sending the request")?;
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut body = Vec::new();
        stream.read_to_end(&mut body).context("reading the reply")?;
        serde_json::from_slice(&body).context("parsing the reply")
    }

    /// Ask the server listening on the first of its paths that answers for its
    /// status.
    pub(crate) fn status(&self) -> anyhow::Result<StatusReport> {
        let reply = self.exchange(Request::Status, Duration::from_secs(10))?;
        match (reply.status, reply.error) {
            (Some(status), _) => Ok(status),
            (None, Some(error)) => Err(anyhow!("the server could not report its status: {error}")),
            (None, None) => Err(anyhow!("empty status reply")),
        }
    }

    /// Ask the server listening on the first of its paths that answers to reload
    /// its config.
    pub(crate) fn reload(&self) -> anyhow::Result<ReloadOutcome> {
        // Loading a new model is lazy, so a reload is quick; allow for a slow disk.
        let reply = self.exchange(Request::Reload, Duration::from_secs(60))?;
        match reply {
            Reply {
                reload: Some(outcome),
                ..
            } => Ok(outcome),
            Reply {
                error: Some(error), ..
            } => Err(anyhow!("the config was not reloaded: {error}")),
            Reply {
                status: Some(_), ..
            } => Err(anyhow!(
                "this server is too old to reload its config; restart it instead"
            )),
            _ => Err(anyhow!("empty reload reply")),
        }
    }

    /// Ask the server listening on the first of its paths that answers to take
    /// itself out of rotation (`drain`), or back in.
    pub(crate) fn drain(&self, drain: bool) -> anyhow::Result<DrainOutcome> {
        let request = if drain {
            Request::Drain
        } else {
            Request::Undrain
        };
        let reply = self.exchange(request, Duration::from_secs(10))?;
        match reply {
            Reply {
                drain: Some(outcome),
                ..
            } => Ok(outcome),
            Reply {
                error: Some(error), ..
            } => Err(anyhow!("the server answered with an error: {error}")),
            // An older server answers any line it doesn't know with a report.
            Reply {
                status: Some(_), ..
            } => Err(anyhow!(
                "this server is too old for `apollo drain`; nothing changed"
            )),
            _ => Err(anyhow!("empty drain reply")),
        }
    }
}
