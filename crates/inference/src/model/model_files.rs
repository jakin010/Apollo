use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_config::{LabelMap, ModelConfig};

/// The contents of the files a model reads besides its weights (a taxonomy,
/// a hash list, a labels file), read when the config is applied. A model
/// loads from these, not from disk, so it always loads what was validated,
/// also after an idle unload, until a reload reads the files again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelFiles {
    pub taxonomy: Option<Arc<str>>,
    pub hash_list: Option<Arc<str>>,
    /// The labels in `labels_file`, parsed. The file isn't read when
    /// `id2label` is set, which overrides it.
    pub labels: Option<LabelMap>,
    /// Why each file that couldn't be read or parsed couldn't, by path.
    pub(super) unread: BTreeMap<String, String>,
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
        let labels =
            read(labels_file).and_then(|(path, text)| match LabelMap::from_json(text.as_bytes()) {
                Ok(labels) => Some(labels),
                Err(e) => {
                    unread.insert(path, e.to_string());
                    None
                }
            });
        Self {
            taxonomy,
            hash_list,
            labels,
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
