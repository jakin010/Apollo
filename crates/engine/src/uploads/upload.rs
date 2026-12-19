use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use apollo_domain::MediaKind;

use super::StagedUpload;
use crate::error::EngineError;

/// An upload being written: its BLAKE3 and size are taken as the bytes
/// arrive. Dropped before [`Upload::finish`], its file is removed.
pub(crate) struct Upload {
    path: PathBuf,
    kind: MediaKind,
    /// `None` while a write holds it, and after a write that failed.
    file: Option<File>,
    hasher: blake3::Hasher,
    size: u64,
    finished: bool,
}

impl Upload {
    /// A new owner-only file in `dir`, which is made owner-only when missing.
    pub(super) fn create(dir: &Path, kind: MediaKind) -> Result<Self, EngineError> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(dir)
            .map_err(|e| EngineError::Upload(format!("creating the upload folder: {e}")))?;
        let path = dir.join(format!("{}.bin", uuid::Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .map_err(|e| EngineError::Upload(format!("creating the file: {e}")))?;
        Ok(Self {
            path,
            kind,
            file: Some(file),
            hasher: blake3::Hasher::new(),
            size: 0,
            finished: false,
        })
    }

    /// Bytes written so far.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    /// Appends `bytes`.
    pub(crate) async fn write(&mut self, bytes: Vec<u8>) -> Result<(), EngineError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(mut file) = self.file.take() else {
            return Err(EngineError::Upload(
                "writing the file: an earlier write failed".into(),
            ));
        };
        self.hasher.update(&bytes);
        self.size += bytes.len() as u64;
        let file = tokio::task::spawn_blocking(move || file.write_all(&bytes).map(|()| file))
            .await
            .map_err(|e| EngineError::Upload(format!("writing the file: {e}")))?
            .map_err(|e| EngineError::Upload(format!("writing the file: {e}")))?;
        self.file = Some(file);
        Ok(())
    }

    /// The written upload. An empty one is refused and removed.
    pub(crate) fn finish(mut self) -> Result<StagedUpload, EngineError> {
        if self.file.take().is_none() {
            return Err(EngineError::Upload(
                "writing the file: an earlier write failed".into(),
            ));
        }
        if self.size == 0 {
            return Err(EngineError::Invalid("the upload has no content".into()));
        }
        self.finished = true;
        Ok(StagedUpload::new(
            self.path.clone(),
            self.kind,
            self.hasher.finalize(),
            self.size,
        ))
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if !self.finished {
            StagedUpload::remove_file(&self.path);
        }
    }
}
