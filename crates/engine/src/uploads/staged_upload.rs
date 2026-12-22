use std::path::{Path, PathBuf};

use apollo_domain::{Input, MediaKind};

use crate::error::EngineError;

/// A written upload, with the BLAKE3 and size of its bytes. Its file is
/// removed when it is dropped, unless a task took it over
/// ([`StagedUpload::keep`]).
#[derive(Debug)]
pub struct StagedUpload {
    path: PathBuf,
    kind: MediaKind,
    blake3: blake3::Hash,
    size: u64,
    kept: bool,
}

impl StagedUpload {
    pub(super) fn new(path: PathBuf, kind: MediaKind, blake3: blake3::Hash, size: u64) -> Self {
        Self {
            path,
            kind,
            blake3,
            size,
            kept: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "only tests read it"))]
    pub(crate) fn kind(&self) -> MediaKind {
        self.kind
    }

    pub(crate) fn blake3(&self) -> &[u8; 32] {
        self.blake3.as_bytes()
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The task input that reads the file.
    pub(crate) fn input(&self) -> Input {
        Input::Bytes {
            path: self.path.clone(),
            kind: self.kind,
        }
    }

    /// Refuses content other than what the request said to expect: another
    /// size, or another BLAKE3.
    pub(crate) fn check(
        &self, expected_blake3: Option<&[u8; 32]>, expected_size: Option<u64>,
    ) -> Result<(), EngineError> {
        if let Some(expected) = expected_size
            && self.size != expected
        {
            return Err(EngineError::UploadMismatch(format!(
                "the upload is {} bytes, not the {expected} bytes of `expected_size`",
                self.size
            )));
        }
        if let Some(expected) = expected_blake3
            && self.blake3.as_bytes() != expected
        {
            return Err(EngineError::UploadMismatch(format!(
                "the upload's BLAKE3 is {}, not the `expected_blake3` {}",
                self.blake3.to_hex(),
                blake3::Hash::from_bytes(*expected).to_hex()
            )));
        }
        Ok(())
    }

    /// Leaves the file in place for the task that reads it, which removes it
    /// when it is done.
    pub(crate) fn keep(mut self) {
        self.kept = true;
    }

    /// Removes `path`, logging any failure but a missing file.
    pub(super) fn remove_file(path: &Path) {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(error = %e, "failed to remove an upload file"),
        }
    }
}

impl Drop for StagedUpload {
    fn drop(&mut self) {
        if !self.kept {
            Self::remove_file(&self.path);
        }
    }
}
