//! Where a model's files come from.

use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use apollo_config::ModelConfig;

use super::Hub;
use crate::error::InferenceError;

/// The place a model loads its files from.
pub(crate) enum ModelSource {
    /// A repo on the Hub, through the local cache.
    Hub(Box<Hub>),
    /// A local folder holding the files a Hub repo has at its top. Nothing is
    /// fetched.
    Folder(PathBuf),
}

impl ModelSource {
    /// The model's `path` folder when it sets one, else its `repo` on the Hub,
    /// cached in `cache_dir` when given.
    pub(crate) fn open(
        cfg: &ModelConfig, cache_dir: Option<&Path>,
    ) -> Result<Self, InferenceError> {
        match &cfg.path {
            Some(folder) => Ok(Self::Folder(PathBuf::from(folder))),
            None => Hub::open(cfg, cache_dir).map(|hub| Self::Hub(Box::new(hub))),
        }
    }

    /// Resolve a file of the model to a local path, fetching it if needed.
    pub(crate) fn file(&self, name: &str) -> Result<PathBuf, InferenceError> {
        match self {
            Self::Hub(hub) => hub.file(name),
            Self::Folder(folder) => Self::folder_file(folder, name)?
                .ok_or_else(|| InferenceError::Config(Self::folder_lacks(folder, name))),
        }
    }

    /// A file the model may lack: `None` when the source has no such file.
    /// Any other failure is an error, so a flaky fetch never silently changes
    /// how a model loads.
    pub(crate) fn optional_file(&self, name: &str) -> Result<Option<PathBuf>, InferenceError> {
        match self {
            Self::Hub(hub) => hub.optional_file(name),
            Self::Folder(folder) => Self::folder_file(folder, name),
        }
    }

    /// A file the model needs; `missing` says why the source may lack it and
    /// is reported only when it does.
    pub(crate) fn required_file(
        &self, name: &str, missing: &str,
    ) -> Result<PathBuf, InferenceError> {
        match self {
            Self::Hub(hub) => hub.required_file(name, missing),
            Self::Folder(folder) => Self::folder_file(folder, name)?.ok_or_else(|| {
                InferenceError::Config(format!("{} ({missing})", Self::folder_lacks(folder, name)))
            }),
        }
    }

    /// The model's single `model.safetensors`.
    pub(crate) fn weights(&self) -> Result<PathBuf, InferenceError> {
        match self {
            Self::Hub(hub) => hub.weights(),
            Self::Folder(_) => self.required_file(Hub::WEIGHTS, Hub::UNSUPPORTED_WEIGHTS),
        }
    }

    /// `name` in `folder`, following symlinks: `None` when there is no such
    /// file, as a Hub 404 is. A file that exists but can't be opened, or isn't
    /// a file, is an error.
    fn folder_file(folder: &Path, name: &str) -> Result<Option<PathBuf>, InferenceError> {
        let path = folder.join(name);
        let unreadable = |reason: String| {
            InferenceError::Config(format!(
                "'{name}' in the folder '{}' cannot be read: {reason}",
                folder.display()
            ))
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            // A dangling symlink is an entry whose target is gone, not an
            // absent file: falling back to defaults would change scores.
            Err(e)
                if e.kind() == ErrorKind::NotFound && std::fs::symlink_metadata(&path).is_ok() =>
            {
                return Err(unreadable(
                    "it is a symlink whose target is missing".to_string(),
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(e.to_string())),
        };
        match file.metadata() {
            Ok(metadata) if metadata.is_file() => Ok(Some(path)),
            Ok(_) => Err(unreadable("it is not a file".to_string())),
            Err(e) => Err(unreadable(e.to_string())),
        }
    }

    fn folder_lacks(folder: &Path, name: &str) -> String {
        format!("the folder '{}' has no '{name}'", folder.display())
    }
}
