use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use apollo_config::AuthConfig;
use apollo_domain::Revocation;

/// The file of revoked tokens and subjects that running servers watch.
pub(crate) struct RevocationFile {
    path: PathBuf,
}

impl RevocationFile {
    /// `[auth].revocation_file`, else `revoked_tokens` in the state directory.
    pub(crate) fn from_config(auth: &AuthConfig) -> Result<Self> {
        let path = match &auth.revocation_file {
            Some(path) => PathBuf::from(path),
            None => crate::daemon::state_dir()?.join("revoked_tokens"),
        };
        Ok(path.into())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Add `entry` (the file is made owner-only if new), on a line of its own,
    /// also after a last line with no newline. The caller holds
    /// [`Self::lock`].
    pub(crate) fn append(&self, entry: &Revocation) -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        let ends_open = std::fs::read(&self.path)
            .ok()
            .is_some_and(|text| text.last().is_some_and(|&b| b != b'\n'));
        let line = if ends_open {
            format!("\n{entry}\n")
        } else {
            format!("{entry}\n")
        };
        file.write_all(line.as_bytes())
            .with_context(|| format!("writing {}", self.path.display()))
    }

    /// Hold a lock on the file's directory while the returned handle is open,
    /// so revokes and undos on this host take turns. (The directory, not a file
    /// of its own: that needs no right to create files there, and leaves
    /// nothing owned by whoever ran it.)
    pub(crate) fn lock(&self) -> Result<File> {
        let dir = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let lock = File::open(dir).with_context(|| format!("opening {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: flock on a file descriptor this function owns.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(anyhow::Error::new(std::io::Error::last_os_error())
                    .context(format!("locking {}", dir.display())));
            }
        }
        Ok(lock)
    }

    /// Remove `entry`'s lines (keeping everything else, and the file's owner
    /// and mode, through a symlink), through a new file put in its place, so a
    /// server never reads half of it. Returns whether the file listed it. The
    /// caller holds [`Self::lock`].
    pub(crate) fn remove(&self, entry: &Revocation) -> Result<bool> {
        let target = match std::fs::canonicalize(&self.path) {
            Ok(target) => target,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => {
                return Err(
                    anyhow::Error::new(e).context(format!("resolving {}", self.path.display()))
                );
            }
        };
        let text = std::fs::read_to_string(&target)
            .with_context(|| format!("reading {}", target.display()))?;
        let listed = text
            .lines()
            .any(|line| Revocation::parse_line(line).ok().flatten().as_ref() == Some(entry));
        if !listed {
            return Ok(false);
        }
        let kept = Self::without_entry(&text, entry);
        let meta =
            std::fs::metadata(&target).with_context(|| format!("reading {}", target.display()))?;
        let tmp = target.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let written = (|| -> std::io::Result<()> {
            let mut file = options.open(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                // The servers read it as its owner did: keep owner and mode.
                let made = file.metadata()?;
                if (meta.uid(), meta.gid()) != (made.uid(), made.gid()) {
                    std::os::unix::fs::fchown(&file, Some(meta.uid()), Some(meta.gid()))?;
                }
            }
            file.set_permissions(meta.permissions())?;
            file.write_all(kept.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&tmp, &target)
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(anyhow::Error::new(e).context(format!(
                "rewriting {} (run this as its owner)",
                target.display()
            )));
        }
        Ok(true)
    }

    /// `text` without the lines that revoke `entry`.
    pub(super) fn without_entry(text: &str, entry: &Revocation) -> String {
        text.lines()
            .filter(|line| Revocation::parse_line(line).ok().flatten().as_ref() != Some(entry))
            .map(|line| format!("{line}\n"))
            .collect()
    }
}

impl From<PathBuf> for RevocationFile {
    fn from(path: PathBuf) -> Self {
        Self { path }
    }
}
