use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::runner::StoredRevision;

/// The revisions the line's tasks run, each read once: a waiting task names
/// its own, and thousands may name the same.
#[derive(Default)]
pub(super) struct RevisionCache(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    revisions: HashMap<String, (Arc<StoredRevision>, u64)>,
    /// Counts the uses: the number beside a revision is that of its last one.
    uses: u64,
}

impl RevisionCache {
    /// The revisions kept: those used last.
    pub(super) const SIZE: usize = 256;

    pub(super) fn get(&self, name: &str) -> Option<Arc<StoredRevision>> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.uses += 1;
        let now = kept.uses;
        let (revision, used) = kept.revisions.get_mut(name)?;
        *used = now;
        Some(Arc::clone(revision))
    }

    pub(super) fn keep(&self, name: &str, revision: StoredRevision) -> Arc<StoredRevision> {
        let revision = Arc::new(revision);
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.uses += 1;
        let now = kept.uses;
        let used = (Arc::clone(&revision), now);
        kept.revisions.insert(name.to_string(), used);
        if kept.revisions.len() > Self::SIZE {
            let oldest = kept.revisions.iter().min_by_key(|(_, (_, used))| *used);
            if let Some(name) = oldest.map(|(name, _)| name.clone()) {
                kept.revisions.remove(&name);
            }
        }
        revision
    }
}
