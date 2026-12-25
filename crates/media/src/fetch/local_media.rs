use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use apollo_domain::{RedactedSource, Url};

use crate::dto::FetchLimits;
use crate::error::MediaError;

/// A locally-available media file. If it was downloaded, the temp dir is held
/// open until this value drops.
pub struct LocalMedia {
    path: PathBuf,
    used_fallback: bool,
    _temp: Option<tempfile::TempDir>,
}

impl LocalMedia {
    pub(super) fn new(path: PathBuf, temp: Option<tempfile::TempDir>) -> Self {
        Self {
            path,
            used_fallback: false,
            _temp: temp,
        }
    }

    /// Path to the file on local disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this content came from the `fallback` source rather than `main`.
    pub fn used_fallback(&self) -> bool {
        self.used_fallback
    }

    /// Adopt an existing local file (e.g. a `ClassifyStream` upload) without
    /// fetching. Not owned by a temp dir, so it is never removed on drop — the
    /// caller owns its lifecycle.
    pub fn adopt(path: PathBuf) -> Self {
        Self::new(path, None)
    }

    /// Read the whole file into memory (used for images).
    pub fn read_bytes(&self) -> Result<Vec<u8>, MediaError> {
        std::fs::read(&self.path)
            .map_err(|e| MediaError::reading(format_args!("reading {:?}", self.path), &e))
    }

    /// Resolve a [`Url`], trying `main` then `fallback`, subject to `limits`.
    pub async fn fetch(url: &Url, limits: &FetchLimits) -> Result<Self, MediaError> {
        let mut errors = Vec::new();
        let mut transient = false;
        let mut too_large = false;
        let mut local_fault = None;
        match Self::resolve(&url.main, limits).await {
            Ok(m) => return Ok(m),
            Err(e) => {
                transient |= e.is_transient();
                too_large |= matches!(e, MediaError::TooLarge(_));
                local_fault = local_fault.or(e.local_fault());
                errors.push(format!(
                    "main <{}>: {e}",
                    RedactedSource::from(url.main.as_str())
                ));
            }
        }
        if let Some(fallback) = &url.fallback {
            match Self::resolve(fallback, limits).await {
                Ok(mut m) => {
                    m.used_fallback = true;
                    return Ok(m);
                }
                Err(e) => {
                    transient |= e.is_transient();
                    too_large |= matches!(e, MediaError::TooLarge(_));
                    local_fault = local_fault.or(e.local_fault());
                    errors.push(format!(
                        "fallback <{}>: {e}",
                        RedactedSource::from(fallback.as_str())
                    ));
                }
            }
        }
        Err(MediaError::AllSourcesFailed {
            input: RedactedSource::from(url.main.as_str()).to_string(),
            errors,
            transient,
            too_large: too_large && !transient,
            local_fault,
        })
    }

    /// Whether `src` names a file on this machine (`file://` or a bare path)
    /// rather than a URL to download: as [`Self::fetch`] resolves it.
    pub fn is_local_source(src: &str) -> bool {
        src.starts_with("file://") || !src.contains("://")
    }

    pub(super) async fn resolve(src: &str, limits: &FetchLimits) -> Result<Self, MediaError> {
        if let Some(rest) = src.strip_prefix("file://") {
            return Self::open_local_blocking(rest, limits).await;
        }
        if let Some((scheme, _)) = src.split_once("://") {
            // A URL with an explicit scheme: it must be permitted, then downloaded.
            if !limits
                .allowed_schemes
                .iter()
                .any(|s| s.eq_ignore_ascii_case(scheme))
            {
                return Err(MediaError::Refused(format!(
                    "scheme '{scheme}' is not allowed"
                )));
            }
            return Self::download(src, limits).await;
        }
        Self::open_local_blocking(src, limits).await
    }

    /// [`Self::open_local`] off the async threads.
    async fn open_local_blocking(path: &str, limits: &FetchLimits) -> Result<Self, MediaError> {
        let (path, limits) = (path.to_string(), limits.clone());
        tokio::task::spawn_blocking(move || Self::open_local(&path, &limits))
            .await
            .map_err(|e| MediaError::Io {
                message: format!("opening a local file: {e}"),
                kind: ErrorKind::Other,
                writing_temp: false,
            })?
    }

    /// Resolve a local-path input under the local-file policy: access is off unless
    /// `allow_local_files` is set, and even then the path must canonicalize (resolving
    /// `..` and symlinks) inside one of `local_roots`. This is the gate that keeps an
    /// untrusted request from reading arbitrary files (e.g. `file:///etc/passwd`).
    ///
    /// A missing file and a file outside the roots produce the same error, so a
    /// caller cannot use the error text to probe which paths exist on the server.
    pub(super) fn open_local(path: &str, limits: &FetchLimits) -> Result<Self, MediaError> {
        if !limits.allow_local_files {
            return Err(MediaError::Refused(
                "local file inputs are disabled (enable limits.allow_local_files and set limits.local_roots)"
                    .into(),
            ));
        }
        let denied = || {
            MediaError::Refused(format!(
                "local path {path:?} does not exist or is outside the permitted roots"
            ))
        };
        let canonical = std::fs::canonicalize(path).map_err(|_| denied())?;
        let inside_root = limits.local_roots.iter().any(|root| {
            std::fs::canonicalize(root)
                .map(|r| canonical.starts_with(&r))
                .unwrap_or(false)
        });
        if !inside_root || !canonical.is_file() {
            return Err(denied());
        }
        Ok(Self::new(canonical, None))
    }
}
