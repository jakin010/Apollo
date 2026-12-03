use std::path::PathBuf;
use std::sync::Arc;

use super::revocations::RevocationSource;

/// Settings for an authentication-enabled server.
pub struct AuthSettings {
    /// PASERK-encoded v4 public key (`k4.public.…`).
    pub public_key: String,
    /// Subjects allowed to access every task.
    pub admin_subjects: Vec<String>,
    /// Subjects allowed to use the `Blocklist` service.
    pub blocklist_subjects: Vec<String>,
    /// Revocation file; a missing file means nothing is revoked.
    pub revocation_file: Option<PathBuf>,
    /// The revocations of instances sharing a database, applied along with the
    /// file's.
    pub shared_revocations: Option<Arc<dyn RevocationSource>>,
}
