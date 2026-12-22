use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use apollo_config::{LabelMap, ModelConfig};

use super::FileHashCache;
use crate::error::{FolderChange, InferenceError};

/// The contents of the files a model reads besides its weights (a taxonomy,
/// a hash list, its labels), read when the config is applied. A model
/// loads from these, not from disk, so it always loads what was validated,
/// also after an idle unload, until a reload reads the files again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelFiles {
    pub taxonomy: Option<Arc<str>>,
    pub hash_list: Option<Arc<str>>,
    /// The labels in `labels_file`, else in a `path` folder's `config.json`
    /// ([`ModelConfig::folder_labels_file`]), parsed. Neither is read when
    /// `id2label` is set, which overrides them.
    pub labels: Option<LabelMap>,
    /// Each file in a `path` model's folder by name, as it was when the
    /// config was applied. Empty for a `repo` model.
    pub stamps: BTreeMap<String, FileStamp>,
    /// The BLAKE3 hex of each file in a `path` model's folder, by name, set
    /// by [`Self::read_hashed`]. `None` until the folder is hashed, and then
    /// the model has no `sr1` or `mr1`; always `None` for a `repo` model.
    pub hashes: Option<BTreeMap<String, String>>,
    /// Why each file that couldn't be read or parsed couldn't, by path.
    pub(super) unread: BTreeMap<String, String>,
}

/// A file's size and modified time; a symlink's are its target's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    /// `None` where the platform doesn't record it.
    pub modified: Option<SystemTime>,
}

impl ModelFiles {
    /// Read `cfg`'s files now. One that cannot be read or parsed is left
    /// out, and loading the model then fails with the reason.
    pub fn read(cfg: &ModelConfig) -> Self {
        let mut unread = BTreeMap::new();
        let mut read = |path: Option<&str>| {
            let path = path?;
            match std::fs::read_to_string(path) {
                Ok(text) => Some((path.to_string(), text)),
                Err(e) => {
                    unread.insert(path.to_string(), e.to_string());
                    None
                }
            }
        };
        let taxonomy = read(cfg.taxonomy_file.as_deref()).map(|(_, text)| Arc::from(text));
        let hash_list = read(cfg.hash_list.as_deref()).map(|(_, text)| Arc::from(text));
        let labels_file = cfg
            .labels_file
            .as_deref()
            .filter(|_| cfg.id2label.is_none());
        let labels = match (labels_file, cfg.folder_labels_file()) {
            (Some(file), _) => {
                read(Some(file)).map(|(path, text)| (path, LabelMap::from_json(text.as_bytes())))
            }
            (None, Some(file)) => read(Some(&file.display().to_string()))
                .map(|(path, text)| (path, LabelMap::from_model_config(text.as_bytes()))),
            (None, None) => None,
        }
        .and_then(|(path, parsed)| {
            parsed
                .map_err(|e| {
                    unread.insert(path, e.to_string());
                })
                .ok()
        });
        let stamps = match cfg.path.as_deref() {
            Some(folder) => folder_stamps(Path::new(folder)).unwrap_or_else(|e| {
                unread.insert(folder.to_string(), e.to_string());
                BTreeMap::new()
            }),
            None => BTreeMap::new(),
        };
        Self {
            taxonomy,
            hash_list,
            labels,
            stamps,
            hashes: None,
            unread,
        }
    }

    /// [`Self::read`], and for a `path` model also the BLAKE3 of each file in
    /// its folder, through `cache`, with the stamps they were hashed at. A
    /// folder that can't be listed or a file that can't be read is an error
    /// naming `model` and the folder or file. What is not a file (a folder,
    /// a dangling symlink) is left out, as [`Self::stamps`] leaves it.
    pub fn read_hashed(
        model: &str, cfg: &ModelConfig, cache: &mut FileHashCache,
    ) -> Result<Self, InferenceError> {
        let mut files = Self::read(cfg);
        let Some(folder) = cfg.path.as_deref() else {
            return Ok(files);
        };
        let folder = Path::new(folder);
        let unreadable = |file: &Path, e: std::io::Error| {
            InferenceError::Config(format!(
                "model `{model}`: '{}' cannot be read: {e}",
                file.display()
            ))
        };
        let mut stamps = BTreeMap::new();
        let mut hashes = BTreeMap::new();
        for (name, path) in folder_files(folder).map_err(|e| unreadable(folder, e))? {
            let (stamp, blake3) = cache.hash(&path).map_err(|e| unreadable(&path, e))?;
            stamps.insert(name.clone(), stamp);
            hashes.insert(name, blake3);
        }
        files.stamps = stamps;
        files.hashes = Some(hashes);
        Ok(files)
    }

    /// Fail when a file in a `path` model's folder changed since its stamp
    /// was taken (its size or modified time differs, it is gone, or it is
    /// new), naming `model` and the file: the model's `sr1` and `mr1` no
    /// longer describe what it would load until the config is reloaded. A
    /// folder or file that can't be read fails too. A `repo` model passes.
    pub fn check_unchanged(&self, model: &str, cfg: &ModelConfig) -> Result<(), InferenceError> {
        let Some(folder) = cfg.path.as_deref() else {
            return Ok(());
        };
        let folder = Path::new(folder);
        let changed = |file: &Path, change: FolderChange| InferenceError::FolderChanged {
            model: model.to_string(),
            file: file.display().to_string(),
            change,
        };
        let listed = folder_files(folder)
            .map_err(|e| changed(folder, FolderChange::Unreadable(e.to_string())))?;
        for (name, stamp) in &self.stamps {
            let path = folder.join(name);
            let now = match std::fs::metadata(&path) {
                Ok(meta) => FileStamp {
                    size: meta.len(),
                    modified: meta.modified().ok(),
                },
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    return Err(changed(&path, FolderChange::Removed));
                }
                Err(e) => return Err(changed(&path, FolderChange::Unreadable(e.to_string()))),
            };
            if now != *stamp {
                return Err(changed(&path, FolderChange::Modified));
            }
        }
        if let Some((_, path)) = listed
            .iter()
            .find(|(name, _)| !self.stamps.contains_key(*name))
        {
            return Err(changed(path, FolderChange::Added));
        }
        Ok(())
    }

    /// `": <why>"` for a file that couldn't be read or parsed.
    pub(crate) fn reason(&self, path: &str) -> String {
        self.unread
            .get(path)
            .map(|why| format!(": {why}"))
            .unwrap_or_default()
    }
}

/// Each file in `folder` by name, with its path: what [`folder_stamps`]
/// stamps. An entry whose metadata can't be read for another reason than a
/// missing target is an error.
fn folder_files(folder: &Path) -> std::io::Result<BTreeMap<String, std::path::PathBuf>> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(std::io::Error::new(
                    e.kind(),
                    format!("'{}': {e}", path.display()),
                ));
            }
        };
        if meta.is_file()
            && let Some(name) = path.file_name()
            && !is_hidden(&name.to_string_lossy())
        {
            files.insert(name.to_string_lossy().into_owned(), path);
        }
    }
    Ok(files)
}

/// The stamp of each file in `folder`, symlinks followed. What is not a file
/// (a folder, a dangling symlink) is left out: a model reads only files, and
/// one it needs that is missing fails its load.
fn folder_stamps(folder: &Path) -> std::io::Result<BTreeMap<String, FileStamp>> {
    let mut stamps = BTreeMap::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let Ok(meta) = std::fs::metadata(entry.path()) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !meta.is_file() || is_hidden(&name) {
            continue;
        }
        stamps.insert(
            name,
            FileStamp {
                size: meta.len(),
                modified: meta.modified().ok(),
            },
        );
    }
    Ok(stamps)
}

// The OS and editors write dot-files into a folder on their own
// (`.DS_Store`, AppleDouble `._*`, swap files); counting them would change
// `sr1` and `mr1` and fail `check_unchanged` without the model changing.
fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}
