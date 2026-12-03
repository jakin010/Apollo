use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};

use super::process::is_alive;
use super::state_dir::pid_path;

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
            let file = Self::open(&path)?;
            // A command looking for the server holds the lock for a moment.
            let mut locked = lock(&file);
            for _ in 0..10 {
                if !matches!(locked, Err(fs::TryLockError::WouldBlock)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                locked = lock(&file);
            }
            match locked {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => return Err(Self::held_by_another(&path)),
                Err(fs::TryLockError::Error(e)) if Self::locks_unsupported(&e) => {
                    tracing::warn!(
                        pid_file = %path.display(),
                        error = %e,
                        "the PID file can't be locked here; checking its PID instead, which \
                         can't stop two starts at the same moment"
                    );
                    if let Some(pid) = Self::read_at(&path)?
                        && pid != std::process::id()
                        && is_alive(pid)
                    {
                        return Err(Self::held_by_another(&path));
                    }
                }
                Err(fs::TryLockError::Error(e)) => {
                    return Err(anyhow::Error::new(e)
                        .context(format!("locking PID file {}", path.display())));
                }
            }
            if !Self::is_at(&file, &path)? {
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

    /// The PID of the running server, or `None` when none runs.
    pub(crate) fn running() -> anyhow::Result<Option<u32>> {
        Self::running_at(&pid_path()?)
    }

    fn running_at(path: &Path) -> anyhow::Result<Option<u32>> {
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(anyhow::Error::new(e).context(format!("reading {}", path.display())));
            }
        };
        // Shared, so two commands asking at once don't take each other for the
        // server.
        let held = match file.try_lock_shared() {
            // Nobody holds it: left by a server that crashed, and its PID may
            // be another program's by now.
            Ok(()) => false,
            Err(fs::TryLockError::WouldBlock) => true,
            // Without locks, the PID is all there is.
            Err(fs::TryLockError::Error(e)) if Self::locks_unsupported(&e) => {
                return Ok(Self::read_at(path)?.filter(|&pid| is_alive(pid)));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(
                    anyhow::Error::new(e).context(format!("locking PID file {}", path.display()))
                );
            }
        };
        drop(file);
        if !held {
            return Ok(None);
        }
        Self::read_at(path)?.map(Some).ok_or_else(|| {
            anyhow!(
                "apollo is running, but its PID file {} holds no PID",
                path.display()
            )
        })
    }

    /// Open the PID file at `path` for writing, without truncating it: another
    /// process may hold it.
    fn open(path: &Path) -> anyhow::Result<fs::File> {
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
        match Self::read_at(path) {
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

    /// The PID recorded at `path`, if the file exists and holds a valid one.
    fn read_at(path: &Path) -> anyhow::Result<Option<u32>> {
        match fs::read_to_string(path) {
            Ok(s) => Ok(s
                .trim()
                .parse()
                .ok()
                // 0 and what doesn't fit a signed PID would signal groups of processes.
                .filter(|&pid| pid > 0 && i32::try_from(pid).is_ok())),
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
}

impl Drop for PidFile {
    fn drop(&mut self) {
        // A file at the path that isn't ours belongs to a later start.
        if Self::is_at(&self.file, &self.path).unwrap_or(false) {
            let _ = fs::remove_file(&self.path);
        }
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
        assert_eq!(PidFile::read_at(&path).unwrap(), Some(std::process::id()));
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

    #[test]
    fn the_running_server_is_the_one_holding_the_pid_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        assert_eq!(PidFile::running_at(&path).unwrap(), None);
        let pid_file = PidFile::create_at(path.clone()).unwrap();
        assert_eq!(
            PidFile::running_at(&path).unwrap(),
            Some(std::process::id())
        );
        drop(pid_file);
        // Left by a crash: the PID is alive, but may be another program's.
        fs::write(&path, ours()).unwrap();
        assert_eq!(PidFile::running_at(&path).unwrap(), None);
    }

    #[test]
    fn a_held_pid_file_naming_no_process_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apollo.pid");
        for text in ["", "not a pid", "0", "-1", "2147483648"] {
            fs::write(&path, text).unwrap();
            let holder = fs::File::open(&path).unwrap();
            holder.lock().unwrap();
            let err = PidFile::running_at(&path).unwrap_err();
            assert!(format!("{err:#}").ends_with("holds no PID"), "{err:#}");
        }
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
