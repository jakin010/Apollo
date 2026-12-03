use std::path::Path;

use super::SocketPath;

/// Removes the socket file when the server stops, unless another server
/// has bound the path since.
pub(crate) struct SocketGuard {
    path: SocketPath,
    /// The socket file's device and inode, as bound.
    file: (u64, u64),
}

impl SocketGuard {
    /// Guard the socket just bound at `path`.
    pub(super) fn bound_at(path: &SocketPath) -> std::io::Result<Self> {
        Ok(Self {
            path: path.clone(),
            file: Self::file_at(path)?,
        })
    }

    /// The device and inode of the file at `path`.
    fn file_at(path: &Path) -> std::io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if Self::file_at(&self.path).ok() != Some(self.file) {
            return;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
