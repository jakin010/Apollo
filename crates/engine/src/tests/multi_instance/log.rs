use std::sync::{Mutex, MutexGuard};

use apollo_domain::TaskState;

use super::{Call, wait_until};
use crate::EventKind;

#[derive(Default)]
pub(super) struct Log {
    entries: Mutex<Vec<(&'static str, Call)>>,
}

impl Log {
    pub(super) fn lock(&self) -> MutexGuard<'_, Vec<(&'static str, Call)>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn push(&self, who: &'static str, call: Call) {
        self.lock().push((who, call));
    }

    pub(super) fn count(&self, f: impl Fn(&str, &Call) -> bool) -> usize {
        self.lock().iter().filter(|(who, c)| f(who, c)).count()
    }

    /// How many times `who` claimed `task`.
    pub(super) fn claims(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| w == who && matches!(c, Call::Claim(id, Some(_)) if id == task))
    }

    /// How many times `who` claimed the delivery of `task`'s webhook.
    pub(super) fn delivery_claims(&self, who: &str, task: &str) -> usize {
        self.count(|w, c| {
            w == who
                && matches!(c, Call::ClaimWebhooks(items) if items.iter().any(|(id, _)| id == task))
        })
    }

    /// Who sent a finished webhook for `task`, and the task state each
    /// carried, in order.
    pub(super) fn finished(&self, task: &str) -> Vec<(&'static str, TaskState)> {
        self.lock()
            .iter()
            .filter_map(|(who, c)| match c {
                Call::Webhook(id, EventKind::Finished, state) if id == task => Some((*who, *state)),
                _ => None,
            })
            .collect()
    }

    /// Wait for a matching entry.
    pub(super) async fn wait_for(&self, what: &str, f: impl Fn(&str, &Call) -> bool) {
        wait_until(what, || self.count(&f) > 0).await;
    }

    /// Once `who` has no item of `task` in flight: wait for the finished
    /// webhook it owes, if it finished an item of `task` (another runner may
    /// have finished them first).
    pub(super) async fn settled(&self, who: &'static str, task: &str) {
        let finished_one = self.count(|w, c| {
            w == who
                && matches!(c, Call::SetItemState(id, _, state, true)
                    if id == task && state.is_terminal())
        }) > 0;
        if finished_one {
            self.delivered(who, task).await;
        }
    }

    /// Wait for `who`'s finished webhook for `task` to be marked delivered:
    /// after that, `who` writes nothing more for it.
    pub(super) async fn delivered(&self, who: &'static str, task: &str) {
        self.wait_for(&format!("{who} delivers the webhook of {task}"), |w, c| {
            w == who && matches!(c, Call::WebhookDelivered(id, _) if id == task)
        })
        .await;
    }
}
