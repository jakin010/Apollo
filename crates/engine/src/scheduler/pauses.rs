use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// The tasks this main gave back because of an error, which it leaves alone for
/// a while: work behind them goes first, and another main may take them at
/// once.
pub(super) struct Pauses {
    /// How long each lasts.
    length: Duration,
    /// When each ends, by task id.
    until: Mutex<HashMap<String, Instant>>,
}

impl Pauses {
    const LENGTH: Duration = Duration::from_secs(10);

    pub(super) fn new(length: Duration) -> Self {
        Self {
            length,
            until: Mutex::default(),
        }
    }

    pub(super) fn begin(&self, task_id: &str) {
        let now = Instant::now();
        let mut until = self.until();
        until.retain(|_, end| *end > now);
        until.insert(task_id.to_string(), now + self.length);
    }

    pub(super) fn holds(&self, task_id: &str) -> bool {
        let until = self.until();
        until.get(task_id).is_some_and(|end| *end > Instant::now())
    }

    fn until(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.until.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for Pauses {
    fn default() -> Self {
        Self::new(Self::LENGTH)
    }
}
