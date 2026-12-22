use std::path::Path;

use serde::{Deserialize, Serialize};

use super::SubjectSecretFile;
use crate::error::ConfigError;

/// `[privacy]` — how the subjects of judge requests are protected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyConfig {
    /// File with the secret that keys the hashes of subjects, relative to the
    /// config file.
    #[serde(default)]
    pub subject_key_secret_file: Option<String>,
}

impl PrivacyConfig {
    /// Reads the secret file, or gives `None` when the config names none.
    /// [`crate::Config::validate`] doesn't, so a config can be checked
    /// without the secret.
    pub fn subject_secret(&self) -> Result<Option<SubjectSecretFile>, ConfigError> {
        self.subject_key_secret_file
            .as_deref()
            .map(|file| SubjectSecretFile::read(Path::new(file)))
            .transpose()
    }
}
