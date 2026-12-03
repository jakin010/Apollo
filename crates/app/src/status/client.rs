use std::path::{Path, PathBuf};
use std::time::Duration;

use super::dto::Reply;
use super::socket_path::check_socket_len;
use super::{DrainOutcome, ReloadOutcome, Request, StatusReport};

/// The first of `paths` a server answers on, with the PID it reports
/// (`None` when it gives no status).
#[cfg(unix)]
pub(crate) fn answering<P: AsRef<Path>>(paths: &[P]) -> Option<(PathBuf, Option<u32>)> {
    let path = paths
        .iter()
        .map(AsRef::as_ref)
        .find(|path| std::os::unix::net::UnixStream::connect(path).is_ok())?;
    Some((
        path.to_path_buf(),
        fetch(&[path]).ok().map(|report| report.pid),
    ))
}

/// Connect to the first of `paths` a server listens on. A path too long for
/// a socket, a socket that is missing, or one that nothing listens on (left
/// by a crash) moves on to the next; any other error stops there. When none
/// answers, the error is the first path's.
#[cfg(unix)]
pub(super) fn connect<P: AsRef<Path>>(
    paths: &[P],
) -> anyhow::Result<std::os::unix::net::UnixStream> {
    use std::io::ErrorKind;

    let mut first: Option<anyhow::Error> = None;
    for path in paths {
        let path = path.as_ref();
        if let Err(e) = check_socket_len(path) {
            first.get_or_insert(e);
            continue;
        }
        match std::os::unix::net::UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                let next = matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused);
                if first.is_none() {
                    first = Some(
                        anyhow::Error::new(e).context(format!("connecting to {}", path.display())),
                    );
                }
                if !next {
                    break;
                }
            }
        }
    }
    Err(first.unwrap_or_else(|| anyhow::anyhow!("no status socket to connect to")))
}

/// Send `request` to the server listening on the first of `paths` that
/// answers (see [`connect`]) and read its reply.
#[cfg(unix)]
pub(super) fn exchange<P: AsRef<Path>>(
    paths: &[P], request: Request, timeout: Duration,
) -> anyhow::Result<Reply> {
    use anyhow::Context;
    use std::io::{Read, Write};

    let mut stream = connect(paths)?;
    stream.set_read_timeout(Some(timeout))?;
    let line: &[u8] = match request {
        Request::Status => b"status\n",
        Request::Reload => b"reload\n",
        Request::Drain => b"drain\n",
        Request::Undrain => b"undrain\n",
    };
    stream.write_all(line).context("sending the request")?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut body = Vec::new();
    stream.read_to_end(&mut body).context("reading the reply")?;
    serde_json::from_slice(&body).context("parsing the reply")
}

/// Ask the server listening on the first of `paths` that answers for its
/// status.
#[cfg(unix)]
pub(crate) fn fetch<P: AsRef<Path>>(paths: &[P]) -> anyhow::Result<StatusReport> {
    use anyhow::anyhow;
    let reply = exchange(paths, Request::Status, Duration::from_secs(10))?;
    match (reply.status, reply.error) {
        (Some(status), _) => Ok(status),
        (None, Some(error)) => Err(anyhow!("the server could not report its status: {error}")),
        (None, None) => Err(anyhow!("empty status reply")),
    }
}

/// Ask the server listening on the first of `paths` that answers to reload
/// its config.
#[cfg(unix)]
pub(crate) fn reload<P: AsRef<Path>>(paths: &[P]) -> anyhow::Result<ReloadOutcome> {
    use anyhow::anyhow;
    // Loading a new model is lazy, so a reload is quick; allow for a slow disk.
    let reply = exchange(paths, Request::Reload, Duration::from_secs(60))?;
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

/// Ask the server listening on the first of `paths` that answers to take
/// itself out of rotation (`drain`), or back in.
#[cfg(unix)]
pub(crate) fn drain<P: AsRef<Path>>(paths: &[P], drain: bool) -> anyhow::Result<DrainOutcome> {
    use anyhow::anyhow;
    let request = if drain {
        Request::Drain
    } else {
        Request::Undrain
    };
    let reply = exchange(paths, request, Duration::from_secs(10))?;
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
