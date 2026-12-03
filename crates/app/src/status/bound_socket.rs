use std::path::{Path, PathBuf};

use super::socket_path::{check_socket_len, runtime_socket_dir, socket_in};

/// Where the server bound its status socket.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct Bound<G> {
    pub path: PathBuf,
    pub guard: G,
    /// Why it isn't in the state directory, when it is in the runtime
    /// directory instead.
    pub fallback_reason: Option<anyhow::Error>,
}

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
/// second place the commands look ([`client_socket_paths`]).
#[cfg(unix)]
pub(crate) fn bind_socket<G>(
    serve: impl Fn(&Path) -> std::io::Result<G>,
) -> anyhow::Result<Bound<G>> {
    bind_in(
        crate::daemon::state_dir(),
        dirs::runtime_dir().as_deref(),
        serve,
    )
}

/// [`bind_socket`] with the state directory `state` and the runtime
/// directory `runtime`.
#[cfg(unix)]
pub(super) fn bind_in<G>(
    state: anyhow::Result<PathBuf>, runtime: Option<&Path>,
    serve: impl Fn(&Path) -> std::io::Result<G>,
) -> anyhow::Result<Bound<G>> {
    use anyhow::Context;

    let bind = |dir: &Path| -> anyhow::Result<(PathBuf, G)> {
        let path = socket_in(dir);
        check_socket_len(&path)?;
        let guard = serve(&path).with_context(|| format!("binding {}", path.display()))?;
        Ok((path, guard))
    };
    let reason = match state.and_then(|dir| bind(&dir)) {
        Ok((path, guard)) => {
            return Ok(Bound {
                path,
                guard,
                fallback_reason: None,
            });
        }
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
    let dir = runtime_socket_dir(runtime);
    match crate::daemon::create_private_dir(&dir).and_then(|()| bind(&dir)) {
        Ok((path, guard)) => Ok(Bound {
            path,
            guard,
            fallback_reason: Some(reason),
        }),
        Err(e) => Err(anyhow::anyhow!(
            "{reason:#}; and in the runtime directory: {e:#}"
        )),
    }
}
