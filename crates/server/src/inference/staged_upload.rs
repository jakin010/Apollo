use std::path::{Path, PathBuf};

/// An upload file staged for a submission. Dropped, it removes the file, so a
/// call that ends early (an error, a client reset, a drain cut) leaves nothing
/// behind; [`keep`](Self::keep) hands the file to the task that reads it.
pub(crate) struct StagedUpload {
    path: PathBuf,
    armed: bool,
}

impl StagedUpload {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Leave the file to its task.
    pub(crate) fn keep(mut self) -> PathBuf {
        self.armed = false;
        std::mem::take(&mut self.path)
    }

    /// Remove the file now, off the async threads.
    pub(crate) async fn discard(mut self) {
        self.armed = false;
        let path = std::mem::take(&mut self.path);
        let target = path.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || Self::remove(&target)).await {
            tracing::warn!(path = %path.display(), error = %e, "failed to remove upload file");
        }
    }

    fn remove(path: &Path) {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), error = %e, "failed to remove upload file");
        }
    }
}

impl Drop for StagedUpload {
    // Removed right here, not in a blocking task: during runtime shutdown,
    // when unfinished handlers are dropped, tokio refuses or cancels blocking
    // tasks, and Drop could not tell. An unlink is one short syscall.
    fn drop(&mut self) {
        if self.armed {
            Self::remove(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_staged_upload_dropped_outside_a_runtime_removes_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.bin");
        std::fs::write(&path, b"abc").unwrap();
        drop(StagedUpload::new(path.clone()));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_staged_upload_dropped_inside_a_runtime_removes_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.bin");
        std::fs::write(&path, b"abc").unwrap();
        drop(StagedUpload::new(path.clone()));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_discarded_staged_upload_is_gone_when_discard_returns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.bin");
        std::fs::write(&path, b"abc").unwrap();
        StagedUpload::new(path.clone()).discard().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn discarding_a_staged_upload_whose_file_is_gone_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        StagedUpload::new(dir.path().join("never-written.bin"))
            .discard()
            .await;
    }

    #[tokio::test]
    async fn a_kept_staged_upload_leaves_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.bin");
        std::fs::write(&path, b"abc").unwrap();
        StagedUpload::new(path.clone()).keep();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(path.exists());
    }

    #[test]
    fn a_staged_upload_dropped_while_its_runtime_shuts_down_removes_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let runtimes = [
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .build()
                .unwrap(),
        ];
        for (n, runtime) in runtimes.into_iter().enumerate() {
            let path = dir.path().join(format!("u{n}.bin"));
            std::fs::write(&path, b"abc").unwrap();
            let staged = StagedUpload::new(path.clone());
            let (started, polled) = std::sync::mpsc::channel();
            // A handler still waiting when the runtime is dropped.
            runtime.spawn(async move {
                let _staged = staged;
                let _ = started.send(());
                std::future::pending::<()>().await;
            });
            runtime.block_on(async {
                while polled.try_recv().is_err() {
                    tokio::task::yield_now().await;
                }
            });
            drop(runtime);
            assert!(!path.exists(), "{} is still there", path.display());
        }
    }
}
