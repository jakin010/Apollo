use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use crate::error::StorageError;

/// The tasks of the line whose row couldn't be read: damaged ones, or those of
/// a newer Apollo. They stay as they are, and each is logged once, not at every
/// look that comes past it.
#[derive(Default)]
pub(crate) struct UnreadTasks(Mutex<HashSet<String>>);

impl UnreadTasks {
    pub(crate) fn note(&self, id: &str, error: &StorageError) {
        if self.is_new(id) {
            tracing::warn!(task = %id, %error, "a task of the line can't be read; leaving it as it is");
        }
    }

    fn is_new(&self, id: &str) -> bool {
        let mut tasks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        !tasks.contains(id) && tasks.insert(id.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_task_is_new_once() {
        let unread = UnreadTasks::default();
        let new = ["a", "b", "a", "b"].map(|id| unread.is_new(id));
        assert_eq!(new, [true, true, false, false]);
    }
}
