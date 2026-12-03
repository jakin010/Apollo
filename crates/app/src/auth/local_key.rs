use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use super::keypair::{generate_keypair, keypair_file};
use super::public_key::public_of;
use super::secret_key::parse_secret;

/// Path of the server's local signing keypair (used when `[auth].public_key` is
/// not configured).
pub(crate) fn local_key_path() -> Result<PathBuf> {
    Ok(crate::daemon::state_dir()?.join("auth.key"))
}

/// The public key of the keypair at `path`, if there is one (never makes one).
pub(super) fn local_public_key_at(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let secret =
                parse_secret(&text).with_context(|| format!("parsing {}", path.display()))?;
            public_of(&secret).map(Some)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
    }
}

/// The public key of the keypair at `path`, made (owner-only) if missing, and
/// whether it was made now.
pub(super) fn load_or_create_keypair_at(path: &Path) -> Result<(String, bool)> {
    if !path.exists() {
        let (public, secret) = generate_keypair()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(path) {
            Ok(mut file) => {
                file.write_all(keypair_file(&public, &secret).as_bytes())
                    .with_context(|| format!("writing {}", path.display()))?;
                return Ok((public, true));
            }
            // Another process created it first: use theirs.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(anyhow::Error::new(e).context(format!("creating {}", path.display())));
            }
        }
    }
    let public = local_public_key_at(path)?
        .ok_or_else(|| anyhow!("{} vanished as it was read", path.display()))?;
    Ok((public, false))
}
