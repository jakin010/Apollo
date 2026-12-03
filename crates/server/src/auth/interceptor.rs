use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tonic::service::Interceptor;
use tonic::{Request, Status};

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
    /// No authentication: every request is allowed and carries no [`Caller`](super::Caller).
    pub fn disabled() -> Self {
        Self { verifier: None }
    }

    /// Enforce authentication with `settings`. Loads the revocation file now,
    /// and fails when it exists but can't be read; with shared revocations, call
    /// [`load_shared_revocations`](Self::load_shared_revocations) before
    /// serving, and [`watch_revocations`](Self::watch_revocations) to pick up
    /// later changes.
    pub fn new(settings: AuthSettings) -> Result<Self, AuthError> {
        Ok(Self {
            verifier: Some(Arc::new(Verifier::new(settings)?)),
        })
    }

    /// Whether authentication is enforced.
    pub fn is_enabled(&self) -> bool {
        self.verifier.is_some()
    }

    /// The revocation file in use, if any.
    pub fn revocation_file(&self) -> Option<&Path> {
        self.verifier.as_ref()?.file()
    }

    /// Whether revocations are also read from a shared database.
    pub fn has_shared_revocations(&self) -> bool {
        self.verifier.as_ref().is_some_and(|v| v.has_shared())
    }

    /// The first read of the shared revocations, whose failure is returned
    /// (a server shouldn't start without them).
    pub async fn load_shared_revocations(&self) -> Result<(), String> {
        match &self.verifier {
            Some(verifier) => verifier.load_shared().await,
            None => Ok(()),
        }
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
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "re-reading the revocation file failed");
                false
            });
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
        if verifier.file().is_none() && !verifier.has_shared() {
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
        let caller = verifier.authenticate(raw)?;
        request.extensions_mut().insert(caller);
        Ok(request)
    }
}
