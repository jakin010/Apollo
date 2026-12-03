use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use super::{Keypair, PublicKey, SecretKey};

/// The file of the server's local signing keypair (used when
/// `[auth].public_key` is not configured).
pub(crate) struct LocalKey {
    path: PathBuf,
}

impl LocalKey {
    pub(crate) fn in_state_dir() -> Result<Self> {
        Ok(crate::daemon::state_dir()?.join("auth.key").into())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The public key of the keypair, if there is one (never makes one).
    pub(super) fn public_key(&self) -> Result<Option<PublicKey>> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => {
                let secret: SecretKey = text
                    .parse()
                    .with_context(|| format!("parsing {}", self.path.display()))?;
                secret.public_key().map(Some)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => {
                Err(anyhow::Error::new(e).context(format!("reading {}", self.path.display())))
            }
        }
    }

    /// The public key of the keypair, made (owner-only) if missing, and whether
    /// it was made now.
    pub(super) fn load_or_create(&self) -> Result<(PublicKey, bool)> {
        if !self.path.exists() {
            let keypair = Keypair::generate()?;
            let text = keypair.file_text()?;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&self.path) {
                Ok(mut file) => {
                    file.write_all(text.as_bytes())
                        .with_context(|| format!("writing {}", self.path.display()))?;
                    return Ok((keypair.public, true));
                }
                // Another process created it first: use theirs.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(
                        anyhow::Error::new(e).context(format!("creating {}", self.path.display()))
                    );
                }
            }
        }
        let public = self
            .public_key()?
            .ok_or_else(|| anyhow!("{} vanished as it was read", self.path.display()))?;
        Ok((public, false))
    }
}

impl From<PathBuf> for LocalKey {
    fn from(path: PathBuf) -> Self {
        Self { path }
    }
}
