use std::path::{Path, PathBuf};

/// The status socket's file name.
pub(super) const SOCKET_FILE: &str = "apollo.sock";

/// The status socket in `dir`.
pub(super) fn socket_in(dir: &Path) -> PathBuf {
    dir.join(SOCKET_FILE)
}

/// The fallback directory for the socket in the runtime dir `runtime`:
/// `$XDG_RUNTIME_DIR/apollo`.
pub(super) fn runtime_socket_dir(runtime: &Path) -> PathBuf {
    runtime.join("apollo")
}

/// Fails when `path` is too long for a Unix socket address, which binding
/// and connecting would refuse with a vaguer error.
#[cfg(unix)]
pub(super) fn check_socket_len(path: &Path) -> anyhow::Result<()> {
    // `sun_path` less its terminating NUL: 107 bytes on Linux, 103 on macOS.
    let max = std::mem::size_of::<libc::sockaddr_un>()
        - std::mem::offset_of!(libc::sockaddr_un, sun_path)
        - 1;
    let len = path.as_os_str().len();
    if len > max {
        anyhow::bail!(
            "the status socket path {} is {len} bytes, more than the {max} a Unix \
             socket allows",
            path.display()
        );
    }
    Ok(())
}

/// Where a client looks for the status socket, in order: in the state
/// directory, then `$XDG_RUNTIME_DIR/apollo/apollo.sock` when the client has a
/// runtime directory. A server binds the second when the state directory
/// can't hold a socket (see [`bind_socket`]), as did earlier builds whenever
/// the server had `$XDG_RUNTIME_DIR`.
pub(crate) fn client_socket_paths() -> anyhow::Result<Vec<PathBuf>> {
    Ok(socket_candidates(
        &crate::daemon::state_dir()?,
        dirs::runtime_dir().as_deref(),
    ))
}

/// The socket in the state directory `state`, then the one in the runtime
/// directory `runtime`.
pub(super) fn socket_candidates(state: &Path, runtime: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![socket_in(state)];
    if let Some(runtime) = runtime {
        let fallback = socket_in(&runtime_socket_dir(runtime));
        if fallback != paths[0] {
            paths.push(fallback);
        }
    }
    paths
}
