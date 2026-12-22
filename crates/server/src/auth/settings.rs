use std::path::PathBuf;
use std::sync::Arc;

use super::revocations::RevocationSource;
use super::scope_subjects::ScopeSubjects;

/// Settings for an authentication-enabled server.
pub struct AuthSettings {
    /// PASERK-encoded v4 public key (`k4.public.…`).
    pub public_key: String,
    /// The subjects of each scope, which a reload may replace.
    pub scopes: ScopeSubjects,
    /// Revocation file; a missing file means nothing is revoked.
    pub revocation_file: Option<PathBuf>,
    /// The revocations of instances sharing a database, applied along with the
    /// file's.
    pub shared_revocations: Option<Arc<dyn RevocationSource>>,
}
