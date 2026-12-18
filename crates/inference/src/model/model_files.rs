use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use apollo_config::{LabelMap, ModelConfig};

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
            unread,
        }
    }

    /// `": <why>"` for a file that couldn't be read or parsed.
    pub(crate) fn reason(&self, path: &str) -> String {
        self.unread
            .get(path)
            .map(|why| format!(": {why}"))
            .unwrap_or_default()
    }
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
        if !meta.is_file() {
            continue;
        }
        stamps.insert(
            entry.file_name().to_string_lossy().into_owned(),
            FileStamp {
                size: meta.len(),
                modified: meta.modified().ok(),
            },
        );
    }
    Ok(stamps)
}
