//! Where uploads are staged, and their size limit.

use std::path::PathBuf;

use crate::Engine;

impl Engine {
    /// Directory under which `ClassifyStream` uploads are staged:
    /// `[app].cache_dir/uploads` when set, otherwise a per-user cache directory
    /// (`~/.cache/apollo/uploads` on Linux, `~/Library/Caches/apollo/uploads` on
    /// macOS). Never the shared system temp dir, where another local user could
    /// pre-create the directory and read or plant uploads. Not created here; see
    /// [`Engine::ensure_upload_dir`].
    pub fn upload_dir(&self) -> PathBuf {
        let base = match &self.inner.cache_dir {
            Some(dir) => dir.clone(),
            None => dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("apollo"),
        };
        base.join("uploads")
    }

    /// Whether `path` is a file directly in [`Engine::upload_dir`], where the
    /// server stages uploads. A task's upload path is read from the database,
    /// which other instances (or anyone who can write to it) share, so a file
    /// anywhere else is never read or removed.
    pub(crate) fn is_staged_upload(&self, path: &std::path::Path) -> bool {
        path.parent() == Some(self.upload_dir().as_path())
            && matches!(
                path.components().next_back(),
                Some(std::path::Component::Normal(_))
            )
    }

    /// Create the upload directory if needed — owner-only (`0700`) on Unix — and
    /// return it.
    pub fn ensure_upload_dir(&self) -> std::io::Result<PathBuf> {
        let dir = self.upload_dir();
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(dir)
    }

    /// Hard cap on accepted upload bytes, mirroring the remote-download cap
    /// (`[limits].max_download`). `None` means unlimited.
    pub fn max_upload_bytes(&self) -> Option<u64> {
        self.live().fetch_limits.max_download_bytes
    }
}
