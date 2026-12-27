use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apollo_config::Config;
use apollo_domain::MediaKind;

use super::{StagedUpload, Upload};
use crate::error::EngineError;
use crate::ext::ConfigExt;

/// The folder uploads are staged in: `uploads` in the cache base
/// (`[app].cache_dir`, else the user's cache folder), never the shared system
/// temp folder, where another local user could plant or read files. Owner-only
/// (`0700`) on Unix, made when the first upload is written.
#[derive(Debug, Clone)]
pub struct Uploads {
    dir: PathBuf,
    /// The uploads of tasks that this main stored or that are tied to it, until
    /// a sweep finds their file gone. The clones share them. The hourly sweep
    /// removes only these, so the uploads of another main sharing the folder
    /// are left alone, also one with another database.
    known: Arc<Mutex<HashSet<PathBuf>>>,
}

impl Uploads {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            known: Arc::default(),
        }
    }

    /// The upload folder of `config`: `uploads` in its cache base.
    pub(crate) fn from_config(config: &Config) -> Self {
        Self::new(config.cache_base().join("uploads"))
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn known(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leaves the file of `upload` in place for the task that reads it, which
    /// removes it when it is done, and the sweep when the task ends elsewhere.
    pub(crate) fn keep(&self, upload: StagedUpload) {
        self.known().insert(upload.path().to_path_buf());
        upload.keep();
    }

    /// Whether `path` is a file directly in this folder. A task's input path
    /// is read from the database, which other instances share, so a file
    /// anywhere else is never read or removed.
    pub(crate) fn is_staged(&self, path: &Path) -> bool {
        path.parent() == Some(self.dir.as_path())
            && matches!(path.components().next_back(), Some(Component::Normal(_)))
    }

    /// Removes task `task_id`'s upload at `path` when it is staged in this
    /// folder (see [`Uploads::is_staged`]); a file anywhere else is left
    /// alone, and one already gone is fine.
    pub(crate) fn remove(&self, task_id: &str, path: &Path) {
        if !self.is_staged(path) {
            return;
        }
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "failed to remove a task's upload");
            }
        }
    }

    /// A new, empty owner-only (`0600`) upload file of `kind`.
    pub async fn create(&self, kind: MediaKind) -> Result<Upload, EngineError> {
        let dir = self.dir.clone();
        // One blocking task opens the file and makes its guard, so a call
        // dropped meanwhile still removes the file: the guard goes with the
        // unclaimed result.
        tokio::task::spawn_blocking(move || Upload::create(&dir, kind))
            .await
            .map_err(|e| EngineError::Upload(format!("creating the file: {e}")))?
    }

    /// `bytes`, sent inline in a request, staged as an upload of `kind`.
    pub async fn stage(
        &self, kind: MediaKind, bytes: Vec<u8>,
    ) -> Result<StagedUpload, EngineError> {
        let mut upload = self.create(kind).await?;
        upload.write(bytes).await?;
        upload.finish()
    }
}
