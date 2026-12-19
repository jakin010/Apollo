use std::path::PathBuf;

#[cfg(unix)]
use anyhow::{Context, anyhow};
use apollo_engine::lifecycle::Engine;

use super::Reloader;
#[cfg(unix)]
use crate::ext::LifecycleExt;
use crate::status::ServerInfo;
#[cfg(unix)]
use crate::status::{BoundSocket, Client, Server, SocketGuard, SocketPath, StatusReport};

/// Where the server's status socket goes: `None` for where
/// [`BoundSocket::bind`](crate::status::BoundSocket::bind) puts it.
pub(super) struct StatusSocket(pub(super) Option<PathBuf>);

#[cfg(unix)]
impl StatusSocket {
    /// Fail when a server answers on this socket, or where the commands look
    /// for it.
    pub(super) async fn refuse_if_answering(&self) -> anyhow::Result<()> {
        // Without a state directory there is nothing to ask; the PID file then
        // reports the missing directory.
        let client = match &self.0 {
            Some(path) => Client::new(vec![path.clone().into()]),
            None => match Client::local() {
                Ok(client) => client,
                Err(_) => return Ok(()),
            },
        };
        let answering = tokio::task::spawn_blocking(move || client.answering())
            .await
            .context("asking the status socket whether apollo runs")?;
        match answering {
            None => Ok(()),
            Some((socket, Some(pid))) => Err(anyhow!(
                "apollo is already running (pid {pid}); it answers on the status socket {}",
                socket.display()
            )),
            Some((socket, None)) => Err(anyhow!(
                "apollo is already running: a server answers on the status socket {}",
                socket.display()
            )),
        }
    }

    /// Serve `apollo status`, `reload` and `drain` on this socket. Failure is
    /// logged, not fatal: the server works without it.
    pub(super) fn start(
        self, engine: &Engine, info: &ServerInfo, reloader: &Reloader,
    ) -> Option<SocketGuard> {
        let serve =
            |path: &SocketPath| Self::serve(path, engine.clone(), info.clone(), reloader.clone());
        let bound = match self.0 {
            Some(path) => BoundSocket::bind_at(path.into(), serve),
            None => BoundSocket::bind(serve),
        };
        match bound {
            Ok(bound) => {
                if let Some(reason) = &bound.fallback_reason {
                    tracing::warn!(
                        socket = %bound.path.display(),
                        reason = %format!("{reason:#}"),
                        "status socket in the runtime directory, as the state directory can't \
                         hold it: only sessions with the same XDG_RUNTIME_DIR reach it"
                    );
                }
                tracing::info!(socket = %bound.path.display(), "status socket ready (`apollo status`)");
                Some(bound.guard)
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "status socket disabled");
                None
            }
        }
    }

    /// Serve the status socket on `path`.
    fn serve(
        path: &SocketPath, engine: Engine, info: ServerInfo, reloader: Reloader,
    ) -> std::io::Result<SocketGuard> {
        let lc = engine.lifecycle().clone();
        let report = move || {
            let engine = engine.clone();
            let info = info.clone();
            async move { Ok(StatusReport::from_engine(&engine, &info).await) }
        };
        let reload = move || {
            let reloader = reloader.clone();
            async move { reloader.reload().await }
        };
        Server::new(report, reload, move |drain| lc.drain_by_hand(drain)).serve(path)
    }
}

#[cfg(not(unix))]
impl StatusSocket {
    pub(super) fn start(
        self, _engine: &Engine, _info: &ServerInfo, _reloader: &Reloader,
    ) -> Option<()> {
        let Self(_path) = self;
        None
    }
}
