use std::time::{Duration, Instant};

use crate::dto::Database;

/// How long out of touch makes the database stale.
const OUT_OF_TOUCH: Duration = Duration::from_secs(5);

/// What the engine knows of its contact with a shared database.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Contact {
    /// Since when it has answered without a break; `None` after a failure.
    pub(crate) connected_since: Option<Instant>,
    /// When it last answered.
    pub(crate) last_ok: Instant,
    pub(crate) lease: Duration,
}

/// Whether a shared database is stale, from one sample to the next.
#[derive(Debug, Default)]
pub(super) struct ContactState {
    stale: bool,
    /// Since the first sample that found it out of touch.
    out_since: Option<Instant>,
}

impl ContactState {
    pub(super) fn step(&mut self, contact: Contact, now: Instant) -> Database {
        match contact.connected_since {
            None => {
                self.out_since.get_or_insert(now);
            }
            Some(_) => self.out_since = None,
        }
        let fresh = now.saturating_duration_since(contact.last_ok) < 2 * contact.lease;
        self.stale = if self.stale {
            let settled = contact
                .connected_since
                .is_some_and(|t| now.saturating_duration_since(t) >= contact.lease / 3);
            !(fresh && settled)
        } else {
            let out = self
                .out_since
                .is_some_and(|t| now.saturating_duration_since(t) >= OUT_OF_TOUCH);
            !fresh || out
        };
        let last_contact = contact.last_ok;
        if self.stale {
            Database::Stale { last_contact }
        } else {
            Database::Ok { last_contact }
        }
    }
}
