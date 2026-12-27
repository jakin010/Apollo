use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use apollo_storage::StorageError;
use apollo_storage::store::Storage;

use crate::ext::MetadataExt;
use crate::uploads::Uploads;

/// Upload files younger than this are never swept: one may still be arriving
/// (a `ClassifyStream`), or its task being stored, here or at another
/// instance sharing the folder.
const SWEEP_AGE: Duration = Duration::from_secs(3600);

/// Removes the staged uploads no unfinished task reads, in the folder of
/// [`Uploads`].
pub(crate) struct UploadSweep {
    uploads: Uploads,
    /// The name of this main, to which its uploads are tied.
    main: String,
    /// Uploads this main has seen an unfinished task of its own read: the later
    /// sweeps remove only these, so the uploads of another main sharing the
    /// folder are left alone, also one with another database.
    known: Mutex<HashSet<PathBuf>>,
}

impl UploadSweep {
    pub(crate) fn new(uploads: Uploads, main: impl Into<String>) -> Self {
        Self {
            uploads,
            main: main.into(),
            known: Mutex::default(),
        }
    }

    pub(super) fn known(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sweep at startup: removes every file in the folder older than an
    /// hour that no unfinished task of any main reads, such as one a crash left
    /// between a task's finish and its upload's removal. Nothing goes when the
    /// database can't name all those that are read.
    pub(crate) async fn sweep_all(&self, store: &dyn Storage) {
        let read = async {
            self.own_uploads(store).await?;
            store.unfinished_uploads().await
        };
        let keep = match read.await {
            Ok(read) => self.staged(read),
            Err(e) => {
                tracing::warn!(error = %e, "upload sweep: could not read which uploads are needed");
                return;
            }
        };
        let dir = self.uploads.dir().to_path_buf();
        let removed = tokio::task::spawn_blocking(move || Self::sweep_dir(&dir, &keep)).await;
        match removed {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "swept orphaned upload files"),
            Err(e) => tracing::warn!(error = %e, "upload sweep: failed"),
        }
    }

    /// The hourly sweep: removes the uploads this main has seen a task of its
    /// own read that are older than an hour and that no unfinished one reads any
    /// more: those of a task that finished or was deleted, also through
    /// another main. Every other file is left alone, and all of them when the
    /// database can't name those that are read.
    pub(crate) async fn sweep_own(&self, store: &dyn Storage) {
        // Read before the files are looked at: an upload is stored with its
        // task, so one still needed is found here.
        let keep = match self.own_uploads(store).await {
            Ok(keep) => keep,
            Err(e) => {
                tracing::warn!(error = %e, "upload sweep: could not read which uploads are needed");
                return;
            }
        };
        let known: Vec<PathBuf> = self.known().iter().cloned().collect();
        let swept = tokio::task::spawn_blocking(move || Self::sweep_paths(known, &keep)).await;
        let (removed, gone) = match swept {
            Ok(swept) => swept,
            Err(e) => {
                tracing::warn!(error = %e, "upload sweep: failed");
                return;
            }
        };
        let mut known = self.known();
        for path in &gone {
            known.remove(path);
        }
        if removed > 0 {
            tracing::info!(removed, "swept orphaned upload files");
        }
    }

    /// Removes the `paths` older than [`SWEEP_AGE`] that aren't in `keep`;
    /// returns how many, and the paths gone now (removed, or found missing).
    fn sweep_paths(paths: Vec<PathBuf>, keep: &HashSet<PathBuf>) -> (usize, Vec<PathBuf>) {
        let mut gone = Vec::new();
        let mut removed = 0;
        for path in paths {
            if keep.contains(&path) {
                continue;
            }
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file_aged(SWEEP_AGE) => {}
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    gone.push(path);
                    continue;
                }
                Err(_) => continue,
            }
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    removed += 1;
                    gone.push(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => gone.push(path),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "upload sweep: remove failed");
                }
            }
        }
        (removed, gone)
    }

    /// The staged uploads that this main's unfinished tasks read, noted as its
    /// own.
    async fn own_uploads(&self, store: &dyn Storage) -> Result<HashSet<PathBuf>, StorageError> {
        let uploads = self.staged(store.uploads_of(&self.main).await?);
        self.known().extend(uploads.iter().cloned());
        Ok(uploads)
    }

    /// Those of `paths` that are staged in the folder: a stored path may name
    /// any file.
    fn staged(&self, paths: Vec<PathBuf>) -> HashSet<PathBuf> {
        let staged = paths
            .into_iter()
            .filter(|path| self.uploads.is_staged(path));
        staged.collect()
    }

    /// Removes the files in `dir` older than [`SWEEP_AGE`] that aren't in
    /// `keep`; returns how many.
    fn sweep_dir(dir: &Path, keep: &HashSet<PathBuf>) -> usize {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "upload sweep: cannot read the folder");
                return 0;
            }
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if keep.contains(&path)
                || !entry
                    .metadata()
                    .is_ok_and(|meta| meta.is_file_aged(SWEEP_AGE))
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
        removed
    }
}
