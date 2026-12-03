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
            if self.put_in_place(&text)? {
                return Ok((keypair.public, true));
            }
        }
        let public = self
            .public_key()?
            .ok_or_else(|| anyhow!("{} vanished as it was read", self.path.display()))?;
        Ok((public, false))
    }

    /// Make the file, owner-only and with `text` complete, unless another
    /// process made it first. Returns whether it was made here. Written aside
    /// and then linked into place, so nobody reads half of it.
    fn put_in_place(&self, text: &str) -> Result<bool> {
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let made = options
            .open(&tmp)
            .and_then(|mut file| {
                file.write_all(text.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| std::fs::hard_link(&tmp, &self.path));
        let _ = std::fs::remove_file(&tmp);
        match made {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            // A file system without hard links.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                match options.open(&self.path).and_then(|mut file| {
                    file.write_all(text.as_bytes())?;
                    file.sync_all()
                }) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                    Err(e) => {
                        Err(anyhow::Error::new(e)
                            .context(format!("creating {}", self.path.display())))
                    }
                }
            }
            Err(e) => {
                Err(anyhow::Error::new(e).context(format!("creating {}", self.path.display())))
            }
        }
    }
}

impl From<PathBuf> for LocalKey {
    fn from(path: PathBuf) -> Self {
        Self { path }
    }
}
