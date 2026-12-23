use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use uuid::Uuid;

use crate::ext::IoErrorExt;

/// The commands that make a scratch folder.
const PREFIXES: [&str; 2] = ["calibrate", "judge-try"];

const LOCK_FILE: &str = "lock";

/// How long a folder without a lock file is left alone after the last write in
/// it: its run may be about to lock it, or go on without a lock.
const UNLOCKED_GRACE: Duration = Duration::from_secs(60 * 60);

/// A throwaway directory, removed when dropped. A killed run leaves its
/// directory behind, so each new one first removes those nobody has locked.
pub(in crate::cli) struct Scratch {
    pub(in crate::cli) path: PathBuf,
    /// Open for the lock, which the OS releases when the process ends. `None`
    /// where files can't be locked.
    lock: Option<File>,
}

impl Scratch {
    /// `prefix` is one of [`PREFIXES`].
    pub(in crate::cli) fn create(prefix: &str) -> anyhow::Result<Self> {
        let base = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("apollo");
        Self::create_in(&base, prefix)
    }

    pub(in crate::cli) fn create_in(base: &Path, prefix: &str) -> anyhow::Result<Self> {
        if let Some(user) = Self::current_user() {
            for problem in Self::remove_leftovers(base, user, File::try_lock) {
                eprintln!("{problem}");
            }
        }
        Self::create_locking(base, prefix, File::try_lock)
    }

    /// Makes the folder and takes its lock with `lock`.
    fn create_locking(
        base: &Path, prefix: &str, lock: impl Fn(&File) -> Result<(), TryLockError>,
    ) -> anyhow::Result<Self> {
        debug_assert!(PREFIXES.contains(&prefix), "{prefix} is never cleaned up");
        for _ in 0..3 {
            let mut scratch = Self {
                path: base.join(format!("{prefix}-{}", Uuid::new_v4())),
                lock: None,
            };
            crate::daemon::create_private_dir(&scratch.path)?;
            let lock_path = scratch.path.join(LOCK_FILE);
            let file = File::create_new(&lock_path)
                .with_context(|| format!("creating {}", lock_path.display()))?;
            match lock(&file) {
                Ok(()) if lock_path.exists() => {
                    scratch.lock = Some(file);
                    return Ok(scratch);
                }
                // Between our open and our lock another run took the folder for
                // a leftover, so make a new one.
                Ok(()) | Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) if e.locks_unsupported() => {
                    // A lock file nobody holds would mark this run as dead.
                    fs::remove_file(&lock_path)
                        .with_context(|| format!("removing {}", lock_path.display()))?;
                    return Ok(scratch);
                }
                Err(TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("locking {}", lock_path.display()));
                }
            }
        }
        bail!(
            "scratch folders in {} keep being removed while they are made",
            base.display()
        )
    }

    /// Removes the folders in `base` that killed runs of `user` left, and
    /// returns a message for each one that couldn't be read or removed.
    fn remove_leftovers(
        base: &Path, user: u32, lock: impl Fn(&File) -> Result<(), TryLockError>,
    ) -> Vec<String> {
        let entries = match fs::read_dir(base) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                return vec![format!(
                    "can't look for old scratch folders in {}: {e}",
                    base.display()
                )];
            }
        };
        let mut problems = Vec::new();
        for entry in entries {
            let path = match entry {
                Ok(entry) if entry.file_name().to_str().is_some_and(Self::is_name) => entry.path(),
                Ok(_) => continue,
                Err(e) => {
                    problems.push(format!(
                        "can't look for old scratch folders in {}: {e}",
                        base.display()
                    ));
                    break;
                }
            };
            match Self::remove_leftover(&path, user, &lock) {
                Ok(ControlFlow::Continue(())) => {}
                Ok(ControlFlow::Break(())) => break,
                // Another run removed it first.
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => problems.push(format!(
                    "can't remove the old scratch folder {}: {e}",
                    path.display()
                )),
            }
        }
        problems
    }

    /// Removes `path` if it is a folder of `user` whose run has ended. Breaks
    /// where files can't be locked: no folder can be told from a live one.
    fn remove_leftover(
        path: &Path, user: u32, lock: impl Fn(&File) -> Result<(), TryLockError>,
    ) -> io::Result<ControlFlow<()>> {
        const KEEP: io::Result<ControlFlow<()>> = Ok(ControlFlow::Continue(()));

        let folder = fs::symlink_metadata(path)?;
        if !folder.is_dir() || Self::owner(&folder) != Some(user) {
            return KEEP;
        }
        let lock_path = path.join(LOCK_FILE);
        let (file, made) = match fs::symlink_metadata(&lock_path) {
            // NFS gives an exclusive lock only to a file open for writing.
            Ok(found) if found.is_file() => (File::options().write(true).open(&lock_path)?, false),
            Ok(_) => return KEEP,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // A time in the future has no age.
                if !Self::last_write(path, &folder)?
                    .elapsed()
                    .is_ok_and(|age| age > UNLOCKED_GRACE)
                {
                    return KEEP;
                }
                // Taking the lock its run would take keeps the two apart, and
                // shows whether locks work here.
                match File::create_new(&lock_path) {
                    Ok(file) => (file, true),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => return KEEP,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        match lock(&file) {
            // Held until the folder is gone.
            Ok(()) => {
                fs::remove_dir_all(path)?;
                KEEP
            }
            Err(TryLockError::WouldBlock) => KEEP,
            Err(TryLockError::Error(e)) => {
                if made {
                    fs::remove_file(&lock_path)?;
                }
                if e.locks_unsupported() {
                    Ok(ControlFlow::Break(()))
                } else {
                    Err(e)
                }
            }
        }
    }

    /// When `folder`, at `path`, or an entry directly in it last changed: a
    /// database that is written to doesn't change its folder.
    fn last_write(path: &Path, folder: &fs::Metadata) -> io::Result<SystemTime> {
        let mut last = folder.modified()?;
        for entry in fs::read_dir(path)? {
            last = last.max(entry?.metadata()?.modified()?);
        }
        Ok(last)
    }

    /// The user this process runs as. `None` where users have no number: no
    /// folder can then be told to be ours.
    fn current_user() -> Option<u32> {
        #[cfg(unix)]
        // SAFETY: geteuid takes no arguments and always succeeds.
        return Some(unsafe { libc::geteuid() });
        #[cfg(not(unix))]
        None
    }

    fn owner(folder: &fs::Metadata) -> Option<u32> {
        #[cfg(unix)]
        return Some(std::os::unix::fs::MetadataExt::uid(folder));
        #[cfg(not(unix))]
        {
            let _ = folder;
            None
        }
    }

    /// Whether `name` is exactly one that [`Scratch::create`] makes.
    fn is_name(name: &str) -> bool {
        PREFIXES.iter().any(|prefix| {
            name.strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|id| {
                    // The parser takes other spellings of a UUID too.
                    Uuid::try_parse(id)
                        .is_ok_and(|uuid| uuid.get_version_num() == 4 && uuid.to_string() == id)
                })
        })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(self.lock.take());
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use tempfile::TempDir;

    use super::*;

    /// A folder as a run leaves it: a database and its WAL file, and `lock`
    /// when `locked_once`.
    fn leftover(base: &Path, name: &str, locked_once: bool) -> PathBuf {
        let path = base.join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("try.db"), "rows").unwrap();
        fs::write(path.join("try.db-wal"), "newer rows").unwrap();
        if locked_once {
            fs::write(path.join(LOCK_FILE), "").unwrap();
        }
        path
    }

    fn name(prefix: &str) -> String {
        format!("{prefix}-{}", Uuid::new_v4())
    }

    /// Makes the folder at `path` and the files in it look last written `by` ago.
    fn age(path: &Path, by: Duration) {
        let files = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().path());
        for path in files.chain([path.to_path_buf()]) {
            File::open(path)
                .unwrap()
                .set_modified(SystemTime::now() - by)
                .unwrap();
        }
    }

    fn owner(path: &Path) -> u32 {
        fs::metadata(path).unwrap().uid()
    }

    const TWO_HOURS: Duration = Duration::from_secs(2 * 60 * 60);

    #[test]
    fn a_new_folder_is_private_locked_and_gone_after_drop() {
        let dir = TempDir::new().unwrap();
        let base = dir.path().join("apollo");
        for prefix in PREFIXES {
            let scratch = Scratch::create_in(&base, prefix).unwrap();
            let path = scratch.path.clone();
            assert_eq!(path.parent(), Some(base.as_path()));
            let made = path.file_name().unwrap().to_str().unwrap();
            assert!(made.starts_with(prefix) && Scratch::is_name(made), "{made}");
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            let other = File::open(path.join(LOCK_FILE)).unwrap();
            assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
            fs::write(path.join("try.db"), "rows").unwrap();
            drop(scratch);
            assert!(!path.exists());
        }
    }

    #[test]
    fn the_next_run_of_either_command_removes_what_killed_runs_left() {
        let dir = TempDir::new().unwrap();
        for prefix in PREFIXES {
            let left = PREFIXES.map(|p| leftover(dir.path(), &name(p), true));
            let _scratch = Scratch::create_in(dir.path(), prefix).unwrap();
            assert!(left.iter().all(|path| !path.exists()));
        }
    }

    #[test]
    fn a_folder_whose_lock_is_held_stays() {
        let dir = TempDir::new().unwrap();
        let held = leftover(dir.path(), &name("judge-try"), true);
        let holder = File::open(held.join(LOCK_FILE)).unwrap();
        holder.lock().unwrap();
        age(&held, TWO_HOURS);
        let first = Scratch::create_in(dir.path(), "calibrate").unwrap();
        let _second = Scratch::create_in(dir.path(), "calibrate").unwrap();
        assert!(held.join("try.db").exists());
        assert!(first.path.exists(), "a live run's folder was removed");
    }

    #[test]
    fn a_folder_without_a_lock_file_goes_only_after_an_hour() {
        let dir = TempDir::new().unwrap();
        let fresh = leftover(dir.path(), &name("calibrate"), false);
        let recent = leftover(dir.path(), &name("calibrate"), false);
        age(&recent, Duration::from_secs(50 * 60));
        let old = leftover(dir.path(), &name("calibrate"), false);
        age(&old, TWO_HOURS);
        let _scratch = Scratch::create_in(dir.path(), "calibrate").unwrap();
        for kept in [fresh, recent] {
            assert!(kept.join("try.db").exists());
            assert!(!kept.join(LOCK_FILE).exists(), "a kept folder was changed");
        }
        assert!(!old.exists());
    }

    #[test]
    fn an_old_folder_without_a_lock_file_stays_while_its_database_is_written() {
        let dir = TempDir::new().unwrap();
        let live = leftover(dir.path(), &name("calibrate"), false);
        age(&live, TWO_HOURS);
        fs::write(live.join("try.db-wal"), "rows just stored").unwrap();
        let folder = fs::metadata(&live).unwrap().modified().unwrap();
        assert!(folder.elapsed().unwrap() > UNLOCKED_GRACE);
        let _scratch = Scratch::create_in(dir.path(), "judge-try").unwrap();
        assert!(live.join("try.db").exists());
        assert!(!live.join(LOCK_FILE).exists(), "a kept folder was changed");
    }

    #[test]
    fn whatever_is_not_a_scratch_folder_stays() {
        let dir = TempDir::new().unwrap();
        let base = dir.path().join("apollo");
        fs::create_dir(&base).unwrap();
        let id = Uuid::new_v4();
        let mut kept: Vec<PathBuf> = [
            "uploads".to_string(),
            "calibrate-".to_string(),
            "calibrate-notes".to_string(),
            format!("calibrate-{}", id.simple()),
            format!("calibrate-{{{id}}}"),
            format!("calibrate-{}", id.to_string().to_uppercase()),
            format!("calibrate-{id}-old"),
            format!("calibrate-{}", Uuid::nil()),
            format!("calibrate{id}"),
            format!("my-calibrate-{id}"),
            format!("judge-{id}"),
            id.to_string(),
        ]
        .iter()
        .map(|name| leftover(&base, name, true))
        .collect();
        for path in &kept {
            age(path, TWO_HOURS);
        }

        let file = base.join(name("calibrate"));
        fs::write(&file, "a file").unwrap();
        kept.push(file);

        let outside = leftover(dir.path(), "outside", true);
        let link = base.join(name("judge-try"));
        symlink(&outside, &link).unwrap();
        kept.push(link);

        // A `lock` that is no file is none that a run made.
        let odd = leftover(&base, &name("calibrate"), false);
        symlink(outside.join(LOCK_FILE), odd.join(LOCK_FILE)).unwrap();
        age(&odd, TWO_HOURS);
        kept.push(odd);

        // One of ours, holding a link out of the folder.
        let ours = leftover(&base, &name("calibrate"), true);
        symlink(&outside, ours.join("link")).unwrap();

        let _scratch = Scratch::create_in(&base, "calibrate").unwrap();
        assert!(!ours.exists());
        for path in kept {
            assert!(fs::symlink_metadata(&path).is_ok(), "{}", path.display());
        }
        assert!(outside.join("try.db").exists());
    }

    #[test]
    fn another_users_folder_stays() {
        let dir = TempDir::new().unwrap();
        let left = leftover(dir.path(), &name("calibrate"), true);
        let user = owner(&left);
        let problems = Scratch::remove_leftovers(dir.path(), user + 1, File::try_lock);
        assert_eq!(problems, Vec::<String>::new());
        assert!(left.join("try.db").exists());
        Scratch::remove_leftovers(dir.path(), user, File::try_lock);
        assert!(!left.exists());
    }

    #[test]
    fn nothing_is_removed_where_files_cannot_be_locked() {
        let dir = TempDir::new().unwrap();
        let with = leftover(dir.path(), &name("calibrate"), true);
        let without = leftover(dir.path(), &name("calibrate"), false);
        age(&without, TWO_HOURS);
        for unsupported in [
            || io::Error::from(ErrorKind::Unsupported),
            || io::Error::from_raw_os_error(libc::ENOLCK),
        ] {
            let lock = |_: &File| Err(TryLockError::Error(unsupported()));
            let problems = Scratch::remove_leftovers(dir.path(), owner(&with), lock);
            assert_eq!(problems, Vec::<String>::new());
            assert!(with.join("try.db").exists());
            assert!(without.join("try.db").exists());
            assert!(!without.join(LOCK_FILE).exists());

            // The run itself goes on, and leaves no lock file that would mark
            // it as dead.
            let scratch = Scratch::create_locking(dir.path(), "calibrate", lock).unwrap();
            assert!(scratch.path.exists());
            assert!(!scratch.path.join(LOCK_FILE).exists());
        }
    }

    #[test]
    fn a_folder_that_cannot_be_removed_is_named_once_and_the_others_still_go() {
        let dir = TempDir::new().unwrap();
        let left = [(); 3].map(|()| leftover(dir.path(), &name("calibrate"), true));
        let calls = std::cell::Cell::new(0);
        let lock = |file: &File| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                return Err(TryLockError::Error(ErrorKind::PermissionDenied.into()));
            }
            file.try_lock()
        };
        let problems = Scratch::remove_leftovers(dir.path(), owner(&left[0]), lock);
        let kept: Vec<_> = left.iter().filter(|path| path.exists()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains(&kept[0].display().to_string()),
            "{problems:?}"
        );
    }

    #[test]
    fn a_missing_base_folder_is_no_problem_and_an_unreadable_one_is_named() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");
        assert!(Scratch::remove_leftovers(&missing, 0, File::try_lock).is_empty());
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        let problems = Scratch::remove_leftovers(&file, 0, File::try_lock);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains(&file.display().to_string()));
    }

    #[test]
    fn a_folder_another_run_took_before_it_was_locked_is_made_anew() {
        let dir = TempDir::new().unwrap();
        for removed in [false, true] {
            let calls = std::cell::Cell::new(0);
            let scratch = Scratch::create_locking(dir.path(), "calibrate", |file| {
                calls.set(calls.get() + 1);
                if calls.get() > 1 {
                    return file.try_lock();
                }
                if !removed {
                    // The other run holds the lock and is removing the folder.
                    return Err(TryLockError::WouldBlock);
                }
                Scratch::remove_leftovers(dir.path(), owner(dir.path()), File::try_lock);
                file.try_lock()
            })
            .unwrap();
            assert_eq!(calls.get(), 2);
            assert!(scratch.path.join(LOCK_FILE).exists());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_lock_that_fails_for_another_reason_is_an_error_and_leaves_no_folder() {
        let dir = TempDir::new().unwrap();
        let denied = |_: &File| Err(TryLockError::Error(ErrorKind::PermissionDenied.into()));
        let err = Scratch::create_locking(dir.path(), "calibrate", denied)
            .err()
            .unwrap();
        assert!(format!("{err:#}").starts_with("locking "), "{err:#}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
