use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use pasetors::Public;
use pasetors::claims::ClaimsValidationRules;
use pasetors::keys::AsymmetricPublicKey;
use pasetors::token::UntrustedToken;
use pasetors::version4::V4;
use tonic::Status;

use super::caller::Caller;
use super::interceptor::AuthError;
use super::revocations::{RevocationSource, Revocations};
use super::settings::AuthSettings;

pub(super) struct Verifier {
    key: AsymmetricPublicKey<V4>,
    admins: HashSet<String>,
    blocklist_writers: HashSet<String>,
    /// In force: the file's and the database's.
    revocations: RwLock<Revocations>,
    file: Option<PathBuf>,
    /// Modification time and size of the revocation file when last loaded.
    loaded: Mutex<Option<(SystemTime, u64)>>,
    from_file: Mutex<Revocations>,
    from_db: Mutex<Revocations>,
    shared: Option<Arc<dyn RevocationSource>>,
    /// The last database read failed.
    db_failing: AtomicBool,
}

impl Verifier {
    /// Loads the revocation file, and fails when it exists but can't be read.
    pub(super) fn new(settings: AuthSettings) -> Result<Self, AuthError> {
        let key = AsymmetricPublicKey::<V4>::try_from(settings.public_key.as_str())
            .map_err(|e| AuthError::Key(e.to_string()))?;
        let verifier = Self {
            key,
            admins: settings.admin_subjects.into_iter().collect(),
            blocklist_writers: settings.blocklist_subjects.into_iter().collect(),
            revocations: RwLock::new(Revocations::default()),
            file: settings.revocation_file,
            loaded: Mutex::new(None),
            from_file: Mutex::new(Revocations::default()),
            from_db: Mutex::new(Revocations::default()),
            shared: settings.shared_revocations,
            db_failing: AtomicBool::new(false),
        };
        verifier.load()?;
        Ok(verifier)
    }

    pub(super) fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    pub(super) fn has_shared(&self) -> bool {
        self.shared.is_some()
    }

    /// The first read of the shared revocations, whose failure is returned.
    pub(super) async fn load_shared(&self) -> Result<(), String> {
        let Some(source) = &self.shared else {
            return Ok(());
        };
        let list = source.revocations().await?;
        *self
            .from_db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Revocations::from_list(list);
        self.apply();
        Ok(())
    }

    /// Put the file's and the database's revocations in force. Returns
    /// whether that changed what is.
    fn apply(&self) -> bool {
        let file = self
            .from_file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let db = self
            .from_db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let next = file.union(&db);
        let mut current = self
            .revocations
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
                *self
                    .from_db
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Revocations::from_list(list);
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
    fn load(&self) -> Result<(), AuthError> {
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
        let version = std::fs::metadata(path)
            .and_then(|m| Ok((m.modified()?, m.len())))
            .ok();
        let mut loaded = self
            .loaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if version == *loaded && version.is_some() {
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
        *loaded = version;
        drop(loaded);
        *self
            .from_file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        Ok(self.apply())
    }

    /// Verify `raw` (an `authorization` value) and identify the caller.
    pub(super) fn authenticate(&self, raw: &str) -> Result<Caller, Status> {
        let token = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
        let untrusted = UntrustedToken::<Public, V4>::try_from(token)
            .map_err(|_| Status::unauthenticated("malformed token"))?;

        // Validate iat/nbf/exp; `allow_non_expiring` accepts long-lived API keys
        // (tokens that *do* carry an exp are still checked against it).
        let mut rules = ClaimsValidationRules::new();
        rules.allow_non_expiring();
        let trusted = pasetors::public::verify(&self.key, &untrusted, &rules, None, None)
            .map_err(|_| Status::unauthenticated("token verification failed"))?;

        let claims = trusted
            .payload_claims()
            .ok_or_else(|| Status::unauthenticated("token has no claims"))?;
        let subject = claims
            .get_claim("sub")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Status::unauthenticated("token has no subject"))?;
        let token_id = claims.get_claim("jti").and_then(|v| v.as_str());

        if self
            .revocations
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .revokes(subject, token_id)
        {
            return Err(Status::unauthenticated("token has been revoked"));
        }
        Ok(Caller {
            subject: subject.to_string(),
            admin: self.admins.contains(subject),
            blocklist_writer: self.blocklist_writers.contains(subject),
        })
    }
}
