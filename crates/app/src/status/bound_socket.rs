use std::path::{Path, PathBuf};

use anyhow::Context;

use super::SocketPath;

/// Where the server bound its status socket.
#[derive(Debug)]
pub(crate) struct BoundSocket<G> {
    pub path: SocketPath,
    pub guard: G,
    /// Why it isn't in the state directory, when it is in the runtime
    /// directory instead.
    pub fallback_reason: Option<anyhow::Error>,
}

impl<G> BoundSocket<G> {
    /// Bind the status socket with `serve`: `apollo.sock` in the state directory,
    /// next to the PID file. It follows `$HOME` (and `$XDG_STATE_HOME` on Linux),
    /// not the login session, so the commands find it whether the server and they
    /// run under systemd, SSH, `su -`, `sudo -H` or cron, given the same `$HOME`
    /// and `$XDG_STATE_HOME`, and logging out doesn't remove it.
    ///
    /// Where the state directory can't hold a socket (a path too long for a
    /// socket address, or a home on a filesystem without sockets, such as sshfs)
    /// and the server has a runtime directory (`$XDG_RUNTIME_DIR`, which Linux
    /// login sessions have), it binds `$XDG_RUNTIME_DIR/apollo/apollo.sock`, the
    /// second place the commands look ([`Client::local`](super::Client::local)).
    pub(crate) fn bind(serve: impl Fn(&SocketPath) -> std::io::Result<G>) -> anyhow::Result<Self> {
        Self::bind_in(
            crate::daemon::state_dir(),
            dirs::runtime_dir().as_deref(),
            serve,
        )
    }

    /// [`Self::bind`] with the state directory `state` and the runtime
    /// directory `runtime`.
    pub(super) fn bind_in(
        state: anyhow::Result<PathBuf>, runtime: Option<&Path>,
        serve: impl Fn(&SocketPath) -> std::io::Result<G>,
    ) -> anyhow::Result<Self> {
        let bind = |dir: &Path| -> anyhow::Result<Self> {
            let path = SocketPath::in_dir(dir);
            path.check_len()?;
            Self::bind_at(path, &serve)
        };
        let reason = match state.and_then(|dir| bind(&dir)) {
            Ok(bound) => return Ok(bound),
            Err(e) => e,
        };
        // A server answering in the state directory owns the path the commands
        // look at first: a socket elsewhere would split them between the two.
        let taken = reason.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
        });
        let Some(runtime) = runtime.filter(|_| !taken) else {
            return Err(reason);
        };
        let dir = SocketPath::runtime_dir(runtime);
        match crate::daemon::create_private_dir(&dir).and_then(|()| bind(&dir)) {
            Ok(bound) => Ok(Self {
                fallback_reason: Some(reason),
                ..bound
            }),
            Err(e) => Err(anyhow::anyhow!(
                "{reason:#}; and in the runtime directory: {e:#}"
            )),
        }
    }

    /// Bind the status socket at `path` with `serve`.
    pub(crate) fn bind_at(
        path: SocketPath, serve: impl Fn(&SocketPath) -> std::io::Result<G>,
    ) -> anyhow::Result<Self> {
        let guard = serve(&path).with_context(|| format!("binding {}", path.display()))?;
        Ok(Self {
            path,
            guard,
            fallback_reason: None,
        })
    }
}
