use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};

/// Per-user directory for the PID file and the daemon log: the state dir on
/// Linux (`~/.local/state/apollo`), the local data dir elsewhere
/// (`~/Library/Application Support/apollo` on macOS), created owner-only.
///
/// Deliberately not the shared system temp dir: there another local user could
/// pre-create `apollo.pid` (making `apollo stop` signal a PID of their choosing)
/// or plant an `apollo.log` symlink that the daemon would append to.
pub(crate) fn state_dir() -> anyhow::Result<PathBuf> {
    let dir = dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .ok_or_else(|| anyhow!("cannot determine a per-user state directory (is $HOME set?)"))?
        .join("apollo");
    create_private_dir(&dir)?;
    Ok(dir)
}

/// Create `dir` (and parents) if missing; a newly created directory is
/// owner-only (`0700`) on Unix.
pub(crate) fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    Ok(())
}

/// Path where a running instance records its PID.
pub(super) fn pid_path() -> anyhow::Result<PathBuf> {
    Ok(state_dir()?.join("apollo.pid"))
}

/// Path the detached daemon logs to.
pub(crate) fn log_path() -> anyhow::Result<PathBuf> {
    Ok(state_dir()?.join("apollo.log"))
}
