//! Model folders in temp dirs, and the model configs tests load from them.

use std::path::Path;

use apollo_config::ModelConfig;

use super::fake_hub::model;

/// A temp folder holding `files`, as a `path` model's folder does.
pub fn model_folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    folder
}

/// A model of `architecture` loaded from `folder`, with the settings in
/// `toml`.
pub fn folder_classifier(architecture: &str, folder: &Path, toml: &str) -> ModelConfig {
    model(&format!(
        "architecture = \"{architecture}\"\npath = {:?}\n{toml}",
        folder.display().to_string()
    ))
}
