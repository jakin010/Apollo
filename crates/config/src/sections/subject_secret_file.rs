use std::fs::{File, Metadata};
use std::io::Read;
use std::path::Path;

use apollo_domain::privacy::SubjectSecret;

use crate::error::ConfigError;

/// What the file of `[privacy].subject_key_secret_file` holds.
#[derive(Debug, Clone)]
pub struct SubjectSecretFile {
    pub secret: SubjectSecret,
    /// The file's group or everyone may read it. Always false where files
    /// have no Unix permissions.
    readable_by_others: bool,
}

impl SubjectSecretFile {
    pub(super) fn read(path: &Path) -> Result<Self, ConfigError> {
        let refused = |reason: String| ConfigError::SecretFile(path.to_path_buf(), reason);
        let (content, metadata) =
            Self::content(path).map_err(|e| refused(format!("can't be read: {e}")))?;
        let secret =
            SubjectSecret::from_file_bytes(&content).map_err(|e| refused(e.to_string()))?;
        Ok(Self {
            secret,
            readable_by_others: Self::is_readable_by_others(&metadata),
        })
    }

    /// What to tell the operator when others may read the file.
    pub fn permission_warning(&self) -> Option<&'static str> {
        self.readable_by_others.then_some(
            "others can read the file of privacy.subject_key_secret_file; let only the server's \
             user read it (chmod 600)",
        )
    }

    /// Both from one open file, so the permissions are those of the content.
    fn content(path: &Path) -> std::io::Result<(Vec<u8>, Metadata)> {
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        let mut content = Vec::new();
        file.read_to_end(&mut content)?;
        Ok((content, metadata))
    }

    #[cfg(unix)]
    fn is_readable_by_others(metadata: &Metadata) -> bool {
        use std::os::unix::fs::PermissionsExt;

        metadata.permissions().mode() & 0o044 != 0
    }

    #[cfg(not(unix))]
    fn is_readable_by_others(_: &Metadata) -> bool {
        false
    }
}
