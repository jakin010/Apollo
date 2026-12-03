use std::path::{Path, PathBuf};

/// Removes the socket file when the server stops, unless another server
/// has bound the path since.
pub(crate) struct SocketGuard {
    path: PathBuf,
    /// The socket file's device and inode, as bound.
    #[cfg(unix)]
    file: (u64, u64),
}

#[cfg(unix)]
impl SocketGuard {
    /// Guard the socket just bound at `path`.
    pub(super) fn bound_at(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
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
        #[cfg(unix)]
        if Self::file_at(&self.path).ok() != Some(self.file) {
            return;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
