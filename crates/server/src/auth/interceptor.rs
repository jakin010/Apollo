use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use pasetors::Public;
use pasetors::claims::ClaimsValidationRules;
use pasetors::keys::AsymmetricPublicKey;
use pasetors::token::UntrustedToken;
use pasetors::version4::V4;
use tonic::service::Interceptor;
use tonic::{Request, Status};

use super::caller::Caller;
use super::revocations::Revocations;
use super::settings::AuthSettings;
use super::verifier::Verifier;

/// Failure setting up authentication.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid PASETO public key: {0}")]
    Key(String),
    #[error("cannot read revocation file `{}`: {source}", path.display())]
    RevocationFile {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Verifies a PASETO v4 public token on each request. Constructed with
/// [`AuthInterceptor::disabled`], it passes every request through unchanged.
#[derive(Clone)]
pub struct AuthInterceptor {
    pub(super) verifier: Option<Arc<Verifier>>,
}

impl AuthInterceptor {
    /// No authentication: every request is allowed and carries no [`Caller`].
    pub fn disabled() -> Self {
        Self { verifier: None }
    }

    /// Enforce authentication with `settings`. Loads the revocation file now,
    /// and fails when it exists but can't be read; with shared revocations, call
    /// [`load_shared_revocations`](Self::load_shared_revocations) before
    /// serving, and [`watch_revocations`](Self::watch_revocations) to pick up
    /// later changes.
    pub fn new(settings: AuthSettings) -> Result<Self, AuthError> {
        let key = AsymmetricPublicKey::<V4>::try_from(settings.public_key.as_str())
            .map_err(|e| AuthError::Key(e.to_string()))?;
        let verifier = Arc::new(Verifier {
            key,
            admins: settings.admin_subjects.into_iter().collect(),
            blocklist_writers: settings.blocklist_subjects.into_iter().collect(),
            revocations: RwLock::new(Revocations::default()),
            file: settings.revocation_file,
            loaded_mtime: Mutex::new(None),
            from_file: Mutex::new(Revocations::default()),
            from_db: Mutex::new(Revocations::default()),
            shared: settings.shared_revocations,
            db_failing: AtomicBool::new(false),
        });
        verifier.load()?;
        Ok(Self {
            verifier: Some(verifier),
        })
    }

    /// Whether authentication is enforced.
    pub fn is_enabled(&self) -> bool {
        self.verifier.is_some()
    }

    /// The revocation file in use, if any.
    pub fn revocation_file(&self) -> Option<&Path> {
        self.verifier.as_ref()?.file.as_deref()
    }

    /// Whether revocations are also read from a shared database.
    pub fn has_shared_revocations(&self) -> bool {
        self.verifier.as_ref().is_some_and(|v| v.shared.is_some())
    }

    /// The first read of the shared revocations, whose failure is returned
    /// (a server shouldn't start without them).
    pub async fn load_shared_revocations(&self) -> Result<(), String> {
        let Some(verifier) = &self.verifier else {
            return Ok(());
        };
        let Some(source) = &verifier.shared else {
            return Ok(());
        };
        let list = source.revocations().await?;
        *verifier.from_db.lock().expect("from_db lock poisoned") = Revocations::from_list(list);
        verifier.apply();
        Ok(())
    }

    /// Re-read the revocation file, and the shared revocations within
    /// `limit`, applying changes. Returns whether what is in force changed.
    pub async fn poll_once(&self, limit: Duration) -> bool {
        let Some(verifier) = self.verifier.clone() else {
            return false;
        };
        let v = Arc::clone(&verifier);
        let file = tokio::task::spawn_blocking(move || v.reload())
            .await
            .unwrap_or(false);
        let db = verifier.reload_db(limit).await;
        file || db
    }

    /// Re-check the revocation file and the shared revocations every `every`
    /// and apply changes. Must be called within a Tokio runtime. No-op when
    /// auth is disabled, or there is neither a file nor shared revocations.
    pub fn watch_revocations(&self, every: Duration) {
        let Some(verifier) = &self.verifier else {
            return;
        };
        if verifier.file.is_none() && verifier.shared.is_none() {
            return;
        }
        let auth = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await; // already loaded
            loop {
                tick.tick().await;
                auth.poll_once(every).await;
            }
        });
    }

    /// Verify `raw` (an `authorization` value) and identify the caller.
    fn authenticate(verifier: &Verifier, raw: &str) -> Result<Caller, Status> {
        let token = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
        let untrusted = UntrustedToken::<Public, V4>::try_from(token)
            .map_err(|_| Status::unauthenticated("malformed token"))?;

        // Validate iat/nbf/exp; `allow_non_expiring` accepts long-lived API keys
        // (tokens that *do* carry an exp are still checked against it).
        let mut rules = ClaimsValidationRules::new();
        rules.allow_non_expiring();
        let trusted = pasetors::public::verify(&verifier.key, &untrusted, &rules, None, None)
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

        if verifier
            .revocations
            .read()
            .expect("revocations lock poisoned")
            .revokes(subject, token_id)
        {
            return Err(Status::unauthenticated("token has been revoked"));
        }
        Ok(Caller {
            subject: subject.to_string(),
            admin: verifier.admins.contains(subject),
            blocklist_writer: verifier.blocklist_writers.contains(subject),
        })
    }
}

impl Interceptor for AuthInterceptor {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        // Auth disabled -> allow, with no caller identity.
        let Some(verifier) = self.verifier.as_deref() else {
            return Ok(request);
        };
        let raw = request
            .metadata()
            .get("authorization")
            .ok_or_else(|| Status::unauthenticated("missing authorization metadata"))?
            .to_str()
            .map_err(|_| Status::unauthenticated("authorization is not valid ASCII"))?;
        let caller = Self::authenticate(verifier, raw)?;
        request.extensions_mut().insert(caller);
        Ok(request)
    }
}
