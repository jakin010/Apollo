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
}

impl ModelFiles {
    /// Read `cfg`'s files now. One that cannot be read is left out, and
    /// loading the model then fails with the reason.
    pub fn read(cfg: &ModelConfig) -> Self {
        let read = |path: &Option<String>| {
            path.as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(Arc::from)
        };
        Self {
            taxonomy: read(&cfg.taxonomy_file),
            hash_list: read(&cfg.hash_list),
        }
    }
}
