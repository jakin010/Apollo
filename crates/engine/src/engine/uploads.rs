//! Where uploads are staged, their size limit, and sweeping orphaned ones.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apollo_domain::Task;

use crate::Engine;
use crate::ext::{MetadataExt, TaskExt};

/// Upload files younger than this are never swept: one may still be arriving
/// (a `ClassifyStream`), here or at another instance sharing the directory.
const UPLOAD_SWEEP_AGE: Duration = Duration::from_secs(3600);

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

    /// How long an upload stream may go without content
    /// (`[limits].upload_idle_timeout`). `None` means no limit.
    pub fn upload_idle_timeout(&self) -> Option<Duration> {
        match self.config().limits.upload_idle_timeout {
            0 => None,
            secs => Some(Duration::from_secs(secs.into())),
        }
    }

    /// Hard cap on accepted upload bytes, mirroring the remote-download cap
    /// (`[limits].max_download`). `None` means unlimited.
    pub fn max_upload_bytes(&self) -> Option<u64> {
        self.live().fetch_limits.max_download_bytes
    }

    /// Remove upload files not in `keep` (what unfinished tasks read) and older
    /// than [`UPLOAD_SWEEP_AGE`] (a shared upload directory may have one
    /// arriving at another instance). Runs at startup.
    pub(super) async fn sweep_uploads(&self, keep: HashSet<PathBuf>) {
        let dir = self.upload_dir();
        if let Err(e) = tokio::task::spawn_blocking(move || Self::sweep_dir(&dir, &keep)).await {
            tracing::warn!(error = %e, "upload sweep: failed");
        }
    }

    fn sweep_dir(dir: &Path, keep: &HashSet<PathBuf>) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "upload sweep: cannot read dir");
                return;
            }
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if keep.contains(&path) {
                continue;
            }
            if !entry
                .metadata()
                .is_ok_and(|m| m.is_file_aged(UPLOAD_SWEEP_AGE))
            {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "upload sweep: remove failed");
                }
            }
        }
        if removed > 0 {
            tracing::info!(removed, "swept orphaned upload files");
        }
    }

    /// Remember `task`'s uploads that are staged on this node, for
    /// [`Engine::sweep_own_uploads`].
    pub(crate) fn note_uploads(&self, task: &Task) {
        let mut known = self
            .inner
            .uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        known.extend(task.upload_paths().filter(|p| self.is_staged_upload(p)));
    }

    /// Remove the old uploads of this process's tasks ([`Engine::note_uploads`])
    /// that no unfinished task reads any more: those of a task deleted through
    /// another instance while it wasn't running here. Runs hourly. Unlike
    /// [`Engine::sweep_uploads`] it leaves every other file alone, so it can't
    /// remove the uploads of a server with another database that shares the
    /// directory.
    pub(crate) async fn sweep_own_uploads(&self) {
        let known: Vec<PathBuf> = {
            let known = self
                .inner
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            known.iter().cloned().collect()
        };
        let mut gone = Vec::new();
        let mut old = Vec::new();
        for path in known {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file_aged(UPLOAD_SWEEP_AGE) => old.push(path),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => gone.push(path),
                Err(_) => {}
            }
        }
        {
            let mut known = self
                .inner
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for path in &gone {
                known.remove(path);
            }
        }
        if old.is_empty() {
            return;
        }
        // Read after the paths: a path is noted once its task is stored, so
        // any that is still needed is found here.
        let tasks = match self.inner.storage.load_incomplete_tasks().await {
            Ok(tasks) => tasks,
            Err(e) => {
                tracing::warn!(error = %e, "upload sweep: could not load the tasks");
                return;
            }
        };
        let keep: HashSet<PathBuf> = tasks.iter().flat_map(TaskExt::upload_paths).collect();
        old.retain(|p| !keep.contains(p));
        if !old.is_empty() {
            self.remove_uploads(old.iter().map(std::path::PathBuf::as_path));
            tracing::info!(removed = old.len(), "swept orphaned upload files");
        }
    }

    /// Best-effort removal of the files among `paths` that are staged uploads
    /// in this node's upload directory (any other path is left alone).
    pub(crate) fn remove_uploads<'a>(&self, paths: impl IntoIterator<Item = &'a std::path::Path>) {
        for path in paths {
            if !self.is_staged_upload(path) {
                continue;
            }
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "failed to remove upload file"
                    );
                    continue;
                }
            }
            self.inner
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(path);
        }
    }
}
