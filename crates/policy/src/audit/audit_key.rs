use std::fmt;

use super::AuditDraw;

/// The key of the audit draw. Who knows it can tell which labels are drawn.
#[derive(Clone)]
pub struct AuditKey([u8; 32]);

impl AuditKey {
    /// The draw of one label of one task.
    pub(crate) fn draw(&self, task_id: &str, set: &str, label: &str) -> AuditDraw {
        let mut hasher = blake3::Hasher::new_keyed(&self.0);
        for id in [task_id, set, label] {
            // Without the lengths, `ab` and `c` would draw like `a` and `bc`.
            hasher.update(&(id.len() as u64).to_le_bytes());
            hasher.update(id.as_bytes());
        }
        AuditDraw::from_hash(&hasher.finalize())
    }
}

/// From `SubjectSecret::audit_key`.
impl From<[u8; 32]> for AuditKey {
    fn from(key: [u8; 32]) -> Self {
        Self(key)
    }
}

impl fmt::Debug for AuditKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditKey").finish_non_exhaustive()
    }
}
