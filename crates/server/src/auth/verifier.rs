use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use pasetors::keys::AsymmetricPublicKey;
use pasetors::version4::V4;

use super::interceptor::AuthError;
use super::revocations::{RevocationSource, Revocations};

pub(super) struct Verifier {
    pub(super) key: AsymmetricPublicKey<V4>,
    pub(super) admins: HashSet<String>,
    pub(super) blocklist_writers: HashSet<String>,
    /// In force: the file's and the database's.
    pub(super) revocations: RwLock<Revocations>,
    pub(super) file: Option<PathBuf>,
    /// Modification time of the revocation file when last loaded.
    pub(super) loaded_mtime: Mutex<Option<SystemTime>>,
    pub(super) from_file: Mutex<Revocations>,
    pub(super) from_db: Mutex<Revocations>,
    pub(super) shared: Option<Arc<dyn RevocationSource>>,
    /// The last database read failed.
    pub(super) db_failing: AtomicBool,
}

impl Verifier {
    /// Put the file's and the database's revocations in force. Returns
    /// whether that changed what is.
    pub(super) fn apply(&self) -> bool {
        let file = self
            .from_file
            .lock()
            .expect("from_file lock poisoned")
            .clone();
        let db = self.from_db.lock().expect("from_db lock poisoned").clone();
        let next = file.union(&db);
        let mut current = self.revocations.write().expect("revocations lock poisoned");
        if *current == next {
            return false;
        }
        tracing::info!(
            ids = next.ids.len(),
            subjects = next.subjects.len(),
            file = file.len(),
            database = db.len(),
            "loaded token revocations"
        );
        *current = next;
        true
    }

    /// Read the database's revocations, waiting `limit` at most. One that
    /// can't be read keeps the previous list (fail closed). Returns whether
    /// what is in force changed.
    pub(super) async fn reload_db(&self, limit: Duration) -> bool {
        let Some(source) = &self.shared else {
            return false;
        };
        match tokio::time::timeout(limit, source.revocations()).await {
            Ok(Ok(list)) => {
                *self.from_db.lock().expect("from_db lock poisoned") = Revocations::from_list(list);
                if self.db_failing.swap(false, Ordering::SeqCst) {
                    tracing::info!("token revocations readable from the database again");
                }
                self.apply()
            }
            failed => {
                if !self.db_failing.swap(true, Ordering::SeqCst) {
                    let error = match failed {
                        Ok(Err(e)) => e,
                        _ => format!("no answer within {limit:?}"),
                    };
                    tracing::warn!(%error, "cannot read token revocations from the database; keeping the previous list");
                }
                false
            }
        }
    }

    /// The first read of the revocation file. A missing file means nothing is
    /// revoked; any other read error is returned, so a server never starts
    /// with an empty list it could not read.
    pub(super) fn load(&self) -> Result<(), AuthError> {
        let Some(path) = &self.file else {
            return Ok(());
        };
        self.read_file()
            .map(|_| ())
            .map_err(|source| AuthError::RevocationFile {
                path: path.clone(),
                source,
            })
    }

    /// Re-read the revocation file if it changed since the last load. A file
    /// that cannot be read keeps the previous list (fail closed); a deleted file
    /// clears it. Returns whether what is in force changed.
    pub(super) fn reload(&self) -> bool {
        match self.read_file() {
            Ok(changed) => changed,
            Err(e) => {
                if let Some(path) = &self.file {
                    tracing::error!(file = %path.display(), error = %e, "cannot read revocation file; keeping the previous list");
                }
                false
            }
        }
    }

    /// Read the revocation file if it changed since the last load and put it
    /// in force. A read error changes nothing. Returns whether what is in
    /// force changed.
    fn read_file(&self) -> std::io::Result<bool> {
        let Some(path) = &self.file else {
            return Ok(false);
        };
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let mut loaded = self
            .loaded_mtime
            .lock()
            .expect("loaded_mtime lock poisoned");
        if mtime == *loaded && mtime.is_some() {
            return Ok(false);
        }
        let next = match std::fs::read_to_string(path) {
            Ok(text) => {
                let (parsed, problems) = Revocations::parse(&text);
                for p in problems {
                    tracing::warn!(file = %path.display(), "revocation file {p}; ignored");
                }
                parsed
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Revocations::default(),
            Err(e) => return Err(e),
        };
        *loaded = mtime;
        drop(loaded);
        *self.from_file.lock().expect("from_file lock poisoned") = next;
        Ok(self.apply())
    }
}
