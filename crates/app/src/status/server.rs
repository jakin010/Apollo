use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};

use super::dto::Reply;
use super::{DrainOutcome, ReloadOutcome, Request, SocketGuard, SocketPath, StatusReport};

/// How long to wait after a connection could not be accepted.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

/// Answers requests on a status socket, from `report`, `reload` or `drain`
/// (`true` to drain, `false` to undo it).
pub(crate) struct Server<F, G, D> {
    report: F,
    reload: G,
    drain: D,
}

impl<F, Fut, G, GFut, D> Server<F, G, D>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<StatusReport>> + Send + 'static,
    G: Fn() -> GFut + Send + Sync + 'static,
    GFut: Future<Output = anyhow::Result<ReloadOutcome>> + Send + 'static,
    D: Fn(bool) -> DrainOutcome + Send + Sync + 'static,
{
    pub(crate) fn new(report: F, reload: G, drain: D) -> Self {
        Self {
            report,
            reload,
            drain,
        }
    }

    /// Serve status reports, reloads and drains on `path` until the returned
    /// guard drops. Each connection sends at most one request line and receives
    /// one JSON [`Reply`]. Must be called within a Tokio runtime.
    pub(crate) fn serve(self, path: &SocketPath) -> std::io::Result<SocketGuard> {
        path.clear_stale()?;
        let listener = UnixListener::bind(path)?;
        let guard = SocketGuard::bound_at(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;

        let server = Arc::new(self);
        tokio::spawn(async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    // Out of file descriptors, say: it would fail again at once.
                    Err(e) => {
                        tracing::warn!(error = %e, "status socket: could not accept a connection");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                        continue;
                    }
                };
                let server = Arc::clone(&server);
                tokio::spawn(async move { server.answer(stream).await });
            }
        });
        Ok(guard)
    }

    async fn answer(&self, mut stream: UnixStream) {
        let request = Request::read(&mut stream).await;
        let reply: Reply = match request {
            Request::Status => (self.report)().await.into(),
            Request::Reload => {
                let outcome = (self.reload)().await;
                if let Err(e) = &outcome {
                    tracing::error!(error = format!("{e:#}"), "reload failed");
                }
                outcome.into()
            }
            Request::Drain | Request::Undrain => (self.drain)(request == Request::Drain).into(),
        };
        if let Ok(body) = serde_json::to_vec(&reply) {
            let _ = stream.write_all(&body).await;
        }
        let _ = stream.shutdown().await;
    }
}
