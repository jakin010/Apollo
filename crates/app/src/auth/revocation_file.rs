use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use apollo_config::AuthConfig;
use apollo_domain::Revocation;

/// The revocation file: `[auth].revocation_file`, else `revoked_tokens` in the
/// state directory.
pub(crate) fn revocation_file(auth: &AuthConfig) -> Result<PathBuf> {
    match &auth.revocation_file {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(crate::daemon::state_dir()?.join("revoked_tokens")),
    }
}

/// Add `entry` to the revocation file at `path` (made owner-only if new), on
/// a line of its own, also after a last line with no newline. The caller
/// holds [`lock_revocations`].
pub(crate) fn append_revocation(path: &Path, entry: &Revocation) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let ends_open = std::fs::read(path)
        .ok()
        .is_some_and(|text| text.last().is_some_and(|&b| b != b'\n'));
    let line = if ends_open {
        format!("\n{entry}\n")
    } else {
        format!("{entry}\n")
    };
    file.write_all(line.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// Hold a lock on the revocation file's directory while the returned handle
/// is open, so revokes and undos on this host take turns. (The directory,
/// not a file of its own: that needs no right to create files there, and
/// leaves nothing owned by whoever ran it.)
pub(crate) fn lock_revocations(path: &Path) -> Result<std::fs::File> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let lock = std::fs::File::open(dir).with_context(|| format!("opening {}", dir.display()))?;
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

/// Remove `entry`'s lines from the revocation file at `path` (keeping
/// everything else, and the file's owner and mode, through a symlink),
/// through a new file put in its place, so a server never reads half of it.
/// Returns whether the file listed it. The caller holds [`lock_revocations`].
pub(crate) fn unrevoke_in_file(path: &Path, entry: &Revocation) -> Result<bool> {
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(anyhow::Error::new(e).context(format!("resolving {}", path.display())));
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
    let kept = without_entry(&text, entry);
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
            if (meta.uid(), meta.gid()) != current_owner(&file)? {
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

/// The owner and group of an open file.
#[cfg(unix)]
fn current_owner(file: &std::fs::File) -> std::io::Result<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.uid(), meta.gid()))
}

/// `text` without the lines that revoke `entry`.
pub(super) fn without_entry(text: &str, entry: &Revocation) -> String {
    text.lines()
        .filter(|line| Revocation::parse_line(line).ok().flatten().as_ref() != Some(entry))
        .map(|line| format!("{line}\n"))
        .collect()
}
