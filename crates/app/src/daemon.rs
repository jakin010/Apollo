//! Daemon lifecycle: the PID file (RAII), graceful-shutdown signal handling, and
//! sending a shutdown signal to a running instance.

use std::fs;
use std::io::Write;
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
fn pid_path() -> anyhow::Result<PathBuf> {
    Ok(state_dir()?.join("apollo.pid"))
}

/// Path the detached daemon logs to.
pub(crate) fn log_path() -> anyhow::Result<PathBuf> {
    Ok(state_dir()?.join("apollo.log"))
}

/// Holds the PID file for as long as the server runs: an exclusive lock on
/// it tells a second start that this one is alive, and dropping it removes
/// the file only while it is still this one.
pub(crate) struct PidFile {
    path: PathBuf,
    /// Open for the lock, which the OS releases when the process ends, so a
    /// crash leaves a file that the next start takes over.
    file: fs::File,
}

impl PidFile {
    /// Record the current process's PID.
    pub(crate) fn create() -> anyhow::Result<Self> {
        Self::create_at(pid_path()?)
    }

    /// [`PidFile::create`] at `path`. Fails when another live process holds
    /// it.
    pub(crate) fn create_at(path: PathBuf) -> anyhow::Result<Self> {
        Self::create_locking(path, fs::File::try_lock)
    }

    /// [`PidFile::create_at`], taking the lock with `lock`.
    fn create_locking(
        path: PathBuf, lock: impl Fn(&fs::File) -> Result<(), fs::TryLockError>,
    ) -> anyhow::Result<Self> {
        // Another start can remove the file between our open and our lock;
        // the lock then holds a file nobody finds, so take the new one.
        for _ in 0..3 {
            let file = open_pid_file(&path)?;
            match lock(&file) {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => return Err(held_by_another(&path)),
                Err(fs::TryLockError::Error(e)) if locks_unsupported(&e) => {
                    tracing::warn!(
                        pid_file = %path.display(),
                        error = %e,
                        "the PID file can't be locked here; checking its PID instead, which \
                         can't stop two starts at the same moment"
                    );
                    if let Some(pid) = read_pid(&path)?
                        && pid != std::process::id()
                        && is_alive(pid)
                    {
                        return Err(held_by_another(&path));
                    }
                }
                Err(fs::TryLockError::Error(e)) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("locking PID file {}", path.display())));
                }
            }
            if !is_at(&file, &path)? {
                continue;
            }
            let pid = std::process::id().to_string();
            // Empty before writing: a reader in between finds no PID, never
            // ours followed by the end of a longer old one.
            file.set_len(0)
                .and_then(|()| (&file).write_all(pid.as_bytes()))
                .with_context(|| format!("writing PID file {}", path.display()))?;
            return Ok(Self { path, file });
        }
        Err(anyhow!(
            "PID file {} keeps being replaced while apollo starts: is another apollo starting?",
            path.display()
        ))
    }

    /// Read the recorded PID, if a PID file exists.
    pub(crate) fn read() -> anyhow::Result<Option<u32>> {
        read_pid(&pid_path()?)
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        // A file at the path that isn't ours belongs to a later start.
        if is_at(&self.file, &self.path).unwrap_or(false) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Open the PID file at `path` for writing, without truncating it: another
/// process may hold it.
fn open_pid_file(path: &Path) -> anyhow::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening PID file {}", path.display()))
}

/// The error for a PID file at `path` that another process holds.
fn held_by_another(path: &Path) -> anyhow::Error {
    match read_pid(path) {
        Ok(Some(pid)) => anyhow!(
            "apollo is already running (pid {pid}); its PID file is {}",
            path.display()
        ),
        _ => anyhow!(
            "apollo is already running: another process holds the PID file {}",
            path.display()
        ),
    }
}

/// Whether `e` says the file system can't lock files at all (no `flock`,
/// or NFS without a lock daemon), rather than that this lock failed.
fn locks_unsupported(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::ENOLCK) {
        return true;
    }
    e.kind() == std::io::ErrorKind::Unsupported
}

/// The PID recorded at `path`, if the file exists and holds one.
fn read_pid(path: &Path) -> anyhow::Result<Option<u32>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(s.trim().parse::<u32>().ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
    }
}

/// Whether `path` still names the open `file`.
#[cfg(unix)]
fn is_at(file: &fs::File, path: &Path) -> anyhow::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let open = file
        .metadata()
        .with_context(|| format!("reading PID file {}", path.display()))?;
    match fs::symlink_metadata(path) {
        Ok(at) => Ok(at.dev() == open.dev() && at.ino() == open.ino()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
    }
}

#[cfg(not(unix))]
fn is_at(_file: &fs::File, path: &Path) -> anyhow::Result<bool> {
    Ok(path.exists())
}

/// Whether a process with `pid` exists (signal 0 probes without signalling).
#[cfg(unix)]
pub(crate) fn is_alive(pid: u32) -> bool {
    // SAFETY: kill() takes only integer arguments and touches no memory of
    // ours; with signal 0 it performs only the existence/permission check.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub fn is_alive(_pid: u32) -> bool {
    true
}

/// Send a graceful-shutdown signal (SIGTERM) to `pid`.
#[cfg(unix)]
pub(crate) fn terminate(pid: u32) -> anyhow::Result<()> {
    // SAFETY: kill() takes only integer arguments and touches no memory of
    // ours, so any pid and signal value is memory-safe.
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc != 0 {
        return Err(anyhow!(
            "could not signal pid {pid}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn terminate(_pid: u32) -> anyhow::Result<()> {
    Err(anyhow!("`stop` is only supported on Unix platforms"))
}

/// Ctrl-C and SIGTERM (Ctrl-C alone elsewhere than Unix). On Unix the
/// listeners stay from [`shutdown_signals`] on, so a signal that comes
/// between two [`Signals::recv`] calls is kept for the next.
pub(crate) struct Signals {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl Signals {
    /// The next Ctrl-C or SIGTERM.
    pub(crate) async fn recv(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Listen for Ctrl-C and SIGTERM from now on. Call it inside the runtime.
pub(crate) fn shutdown_signals() -> anyhow::Result<Signals> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Signals {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }
    #[cfg(not(unix))]
    {
        Ok(Signals {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ours() -> String {
        std::process::id().to_string()
    }

    #[test]
    fn a_pid_file_records_this_process_and_is_removed_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let pid_file = PidFile::create_at(path.clone()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
        assert_eq!(read_pid(&path).unwrap(), Some(std::process::id()));
        drop(pid_file);
        assert!(!path.exists(), "the PID file stayed");
    }

    #[test]
    fn a_second_pid_file_on_a_held_path_is_refused_and_leaves_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let first = PidFile::create_at(path.clone()).unwrap();
        let err = PidFile::create_at(path.clone()).err().unwrap();
        assert_eq!(
            format!("{err:#}"),
            format!(
                "apollo is already running (pid {}); its PID file is {}",
                ours(),
                path.display()
            )
        );
        // The refused one removed nothing.
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
        drop(first);
        assert!(!path.exists());
    }

    #[test]
    fn a_held_pid_file_without_a_pid_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        fs::write(&path, "not a pid").unwrap();
        let holder = fs::File::open(&path).unwrap();
        holder.lock().unwrap();
        let err = PidFile::create_at(path.clone()).err().unwrap();
        assert_eq!(
            format!("{err:#}"),
            format!(
                "apollo is already running: another process holds the PID file {}",
                path.display()
            )
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "not a pid");
    }

    #[test]
    fn a_pid_file_left_by_a_crashed_server_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        // Longer than our PID, so a write without truncating would show.
        fs::write(&path, "4294967295000\n").unwrap();
        let pid_file = PidFile::create_at(path.clone()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
        drop(pid_file);
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_pid_file_leaves_a_later_servers_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let first = PidFile::create_at(path.clone()).unwrap();
        // Someone removed it and another server took the path.
        fs::remove_file(&path).unwrap();
        let second = PidFile::create_at(path.clone()).unwrap();
        drop(first);
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
        drop(second);
        assert!(!path.exists());
    }

    #[test]
    fn dropping_a_pid_file_someone_removed_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let pid_file = PidFile::create_at(path.clone()).unwrap();
        fs::remove_file(&path).unwrap();
        drop(pid_file);
        assert!(!path.exists());
    }

    /// A lock that fails with `error`, as on a file system without locks.
    fn failing_lock(
        error: fn() -> std::io::Error,
    ) -> impl Fn(&fs::File) -> Result<(), fs::TryLockError> {
        move |_| Err(fs::TryLockError::Error(error()))
    }

    fn unsupported() -> std::io::Error {
        std::io::Error::from(std::io::ErrorKind::Unsupported)
    }

    #[cfg(unix)]
    /// The PID of a process that has exited.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[cfg(unix)]
    #[test]
    fn without_locks_a_pid_file_naming_a_live_process_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        fs::write(&path, other.id().to_string()).unwrap();
        let err = PidFile::create_locking(path.clone(), failing_lock(unsupported))
            .err()
            .unwrap();
        assert_eq!(
            format!("{err:#}"),
            format!(
                "apollo is already running (pid {}); its PID file is {}",
                other.id(),
                path.display()
            )
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), other.id().to_string());
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn without_locks_a_pid_file_naming_a_dead_process_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        fs::write(&path, format!("{}000", dead_pid())).unwrap();
        let pid_file = PidFile::create_locking(path.clone(), failing_lock(unsupported)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
        drop(pid_file);
        assert!(!path.exists());
    }

    #[test]
    fn without_locks_a_missing_pid_file_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let _pid_file = PidFile::create_locking(path.clone(), failing_lock(unsupported)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
    }

    #[test]
    fn without_locks_a_pid_file_holding_no_pid_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        fs::write(&path, "not a pid").unwrap();
        let _pid_file = PidFile::create_locking(path.clone(), failing_lock(unsupported)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
    }

    #[cfg(unix)]
    #[test]
    fn on_nfs_without_a_lock_daemon_the_pid_file_is_still_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        let no_lock_daemon = || std::io::Error::from_raw_os_error(libc::ENOLCK);
        let _pid_file =
            PidFile::create_locking(path.clone(), failing_lock(no_lock_daemon)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ours());
    }

    #[test]
    fn a_lock_that_fails_for_another_reason_fails_the_start_and_names_the_pid_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        fs::write(&path, "1234").unwrap();
        let denied = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let err = PidFile::create_locking(path.clone(), failing_lock(denied))
            .err()
            .unwrap();
        assert!(
            format!("{err:#}").starts_with(&format!("locking PID file {}: ", path.display())),
            "{err:#}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "1234");
    }

    #[test]
    fn a_pid_file_in_a_missing_directory_names_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing").join("apollo.pid");
        let err = PidFile::create_at(path.clone()).err().unwrap();
        assert!(
            format!("{err:#}").starts_with(&format!("opening PID file {}: ", path.display())),
            "{err:#}"
        );
    }
}
