use std::sync::{Mutex, MutexGuard, PoisonError};

use apollo_domain::TaskState;

use super::Call;
use crate::dto::EventKind;

/// What every instance did, in order.
#[derive(Default)]
pub(super) struct Log {
    entries: Mutex<Vec<(&'static str, Call)>>,
}

impl Log {
    pub(super) fn push(&self, who: &'static str, call: Call) {
        self.entries().push((who, call));
    }

    pub(super) fn count(&self, f: impl Fn(&str, &Call) -> bool) -> usize {
        self.entries().iter().filter(|(who, c)| f(who, c)).count()
    }

    /// How many calls of `who` created, wrote, claimed or delivered `task`.
    pub(super) fn changes(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && c.changed(task))
    }

    /// How many claims of `task` `who` took.
    pub(super) fn claims(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && matches!(c, Call::Claim(t, Some(_)) if t == task))
    }

    /// How many result batches `who` wrote for `task` that landed.
    pub(super) fn batches(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && *c == Call::WriteBatch(task.to_string(), true))
    }

    /// How many finishes of `task` landed, from any instance.
    pub(super) fn finishes(&self, task: &str) -> usize {
        self.count(|_, c| matches!(c, Call::FinishTask(t, _, true) if t == task))
    }

    /// How many delivery claims of `task`'s event `who` took.
    pub(super) fn delivery_claims(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| {
            w == who && matches!(c, Call::ClaimEvents(ids) if ids.iter().any(|t| t == task))
        })
    }

    /// How many times `who` marked `task`'s event delivered.
    pub(super) fn deliveries(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && *c == Call::MarkDelivered(task.to_string(), true))
    }

    /// How many times `who` handed the delivery claim of `task`'s event back.
    pub(super) fn hand_backs(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && *c == Call::ReleaseEvent(task.to_string(), true))
    }

    /// `who`'s content-cache lookups of `content_hash`, as (hits, misses).
    pub(super) fn lookups(&self, who: &str, content_hash: &str) -> (usize, usize) {
        let count = |hit: bool| {
            self.count(|w, c| w == who && *c == Call::CacheLookup(content_hash.to_string(), hit))
        };
        (count(true), count(false))
    }

    /// How many values of `task` `who` stored in the content cache.
    pub(super) fn stores(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && *c == Call::CacheStore(task.to_string(), true))
    }

    /// Who took a FINISHED webhook of `task`, and the state each carried,
    /// in order.
    pub(super) fn finished(&self, task: &str) -> Vec<(&'static str, TaskState)> {
        self.entries()
            .iter()
            .filter_map(|(who, c)| match c {
                Call::Webhook(id, EventKind::Finished, state) if id == task => Some((*who, *state)),
                _ => None,
            })
            .collect()
    }

    fn entries(&self) -> MutexGuard<'_, Vec<(&'static str, Call)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
