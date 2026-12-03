use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_config::ModelConfig;

/// The contents of the files a model reads besides its weights (a taxonomy,
/// a hash list), read when the config is applied. A model loads from these,
/// not from disk, so it always loads what was validated, also after an idle
/// unload, until a reload reads the files again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelFiles {
    pub taxonomy: Option<Arc<str>>,
    pub hash_list: Option<Arc<str>>,
    /// Why each file that couldn't be read couldn't, by path.
    pub(super) unread: BTreeMap<String, String>,
}

impl ModelFiles {
    /// Read `cfg`'s files now. One that cannot be read is left out, and
    /// loading the model then fails with the reason.
    pub fn read(cfg: &ModelConfig) -> Self {
        let mut unread = BTreeMap::new();
        let mut read = |path: &Option<String>| {
            let path = path.as_deref()?;
            match std::fs::read_to_string(path) {
                Ok(text) => Some(Arc::from(text)),
                Err(e) => {
                    unread.insert(path.to_string(), e.to_string());
                    None
                }
            }
        };
        Self {
            taxonomy: read(&cfg.taxonomy_file),
            hash_list: read(&cfg.hash_list),
            unread,
        }
    }

    /// `": <why>"` for a file that couldn't be read.
    pub(crate) fn reason(&self, path: &str) -> String {
        self.unread
            .get(path)
            .map(|why| format!(": {why}"))
            .unwrap_or_default()
    }
}
