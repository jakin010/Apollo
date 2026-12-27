use std::collections::BTreeSet;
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

    /// How many claims were put on `task`, with the one it was stored under, and
    /// how many of them were taken off again before its finish.
    pub(super) fn claims_and_frees(&self, task: &str) -> (usize, usize) {
        let claims = self.count(|_, c| match c {
            Call::CreateTask(id, claimed) => id == task && *claimed,
            Call::Claim(id, taken) => id == task && taken.is_some(),
            _ => false,
        });
        let frees = self.count(|_, c| *c == Call::Free(task.to_string(), true));
        (claims, frees)
    }

    /// The tasks `who` claimed while it held `task`, or still held when it
    /// claimed `task`.
    pub(super) fn beside(&self, who: &str, task: &str) -> BTreeSet<String> {
        let (mut held, mut beside) = (Vec::new(), BTreeSet::new());
        for (_, call) in self.entries().iter().filter(|(w, _)| *w == who) {
            match call {
                Call::Claim(id, Some(_)) => {
                    held.push(id.clone());
                    if held.iter().any(|id| id == task) {
                        beside.extend(held.iter().filter(|id| *id != task).cloned());
                    }
                }
                Call::FinishTask(id, _, true) | Call::Free(id, true) => {
                    held.retain(|held| held != id);
                }
                _ => {}
            }
        }
        beside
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
