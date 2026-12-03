use std::path::Path;

use super::dto::Reply;
use super::request::read_request;
use super::{DrainOutcome, ReloadOutcome, Request, SocketGuard, StatusReport};

/// Clear the way to bind the status socket at `path`: a socket no server
/// answers on is left from one that did not shut down cleanly and is
/// removed; one a server answers on is that server's, and binding fails.
#[cfg(unix)]
pub(super) fn clear_stale_socket(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!(
                "another apollo server answers on the status socket {}",
                path.display()
            ),
        ));
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Serve status reports, reloads and drains on `path` until the returned
/// guard drops. Each connection sends at most one request line and receives
/// one JSON [`Reply`], from `report`, `reload` or `drain` (`true` to drain,
/// `false` to undo it). Must be called within a Tokio runtime.
#[cfg(unix)]
pub(crate) fn serve_socket<F, Fut, G, GFut, D>(
    path: &Path, report: F, reload: G, drain: D,
) -> std::io::Result<SocketGuard>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<StatusReport>> + Send + 'static,
    G: Fn() -> GFut + Send + Sync + 'static,
    GFut: std::future::Future<Output = anyhow::Result<ReloadOutcome>> + Send + 'static,
    D: Fn(bool) -> DrainOutcome + Send + Sync + 'static,
{
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::AsyncWriteExt;

    clear_stale_socket(path)?;
    let listener = tokio::net::UnixListener::bind(path)?;
    let guard = SocketGuard::bound_at(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;

    let handlers = std::sync::Arc::new((report, reload, drain));
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let handlers = std::sync::Arc::clone(&handlers);
            tokio::spawn(async move {
                let request = read_request(&mut stream).await;
                let reply = match request {
                    Request::Status => match (handlers.0)().await {
                        Ok(status) => Reply {
                            status: Some(status),
                            ..Default::default()
                        },
                        Err(e) => Reply {
                            error: Some(format!("{e:#}")),
                            ..Default::default()
                        },
                    },
                    Request::Reload => match (handlers.1)().await {
                        Ok(outcome) => Reply {
                            reload: Some(outcome),
                            ..Default::default()
                        },
                        Err(e) => Reply {
                            error: Some(format!("{e:#}")),
                            ..Default::default()
                        },
                    },
                    Request::Drain | Request::Undrain => Reply {
                        drain: Some((handlers.2)(request == Request::Drain)),
                        ..Default::default()
                    },
                };
                if let Ok(body) = serde_json::to_vec(&reply) {
                    let _ = stream.write_all(&body).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok(guard)
}
