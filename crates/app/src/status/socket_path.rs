use std::ops::Deref;
use std::path::{Path, PathBuf};

/// Where a status socket is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SocketPath(PathBuf);

/// The status socket's file name.
const SOCKET_FILE: &str = "apollo.sock";

impl SocketPath {
    /// The status socket in `dir`.
    pub(super) fn in_dir(dir: &Path) -> Self {
        Self(dir.join(SOCKET_FILE))
    }

    /// The fallback directory for the socket in the runtime dir `runtime`:
    /// `$XDG_RUNTIME_DIR/apollo`.
    pub(super) fn runtime_dir(runtime: &Path) -> PathBuf {
        runtime.join("apollo")
    }

    /// The socket in the state directory `state`, then the one in the runtime
    /// directory `runtime`.
    pub(super) fn candidates(state: &Path, runtime: Option<&Path>) -> Vec<Self> {
        let mut paths = vec![Self::in_dir(state)];
        if let Some(runtime) = runtime {
            let fallback = Self::in_dir(&Self::runtime_dir(runtime));
            if fallback != paths[0] {
                paths.push(fallback);
            }
        }
        paths
    }

    /// Fails when it is too long for a Unix socket address, which binding
    /// and connecting would refuse with a vaguer error.
    pub(super) fn check_len(&self) -> anyhow::Result<()> {
        // `sun_path` less its terminating NUL: 107 bytes on Linux, 103 on macOS.
        let max = std::mem::size_of::<libc::sockaddr_un>()
            - std::mem::offset_of!(libc::sockaddr_un, sun_path)
            - 1;
        let len = self.0.as_os_str().len();
        if len > max {
            anyhow::bail!(
                "the status socket path {} is {len} bytes, more than the {max} a Unix \
             socket allows",
                self.0.display()
            );
        }
        Ok(())
    }

    /// Clear the way to bind the status socket here: a socket no server
    /// answers on is left from one that did not shut down cleanly and is
    /// removed; one a server answers on is that server's, and binding fails.
    pub(super) fn clear_stale(&self) -> std::io::Result<()> {
        match std::fs::symlink_metadata(&self.0) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        if std::os::unix::net::UnixStream::connect(&self.0).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!(
                    "another apollo server answers on the status socket {}",
                    self.0.display()
                ),
            ));
        }
        match std::fs::remove_file(&self.0) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

impl From<PathBuf> for SocketPath {
    fn from(path: PathBuf) -> Self {
        Self(path)
    }
}

impl AsRef<Path> for SocketPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Deref for SocketPath {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}
