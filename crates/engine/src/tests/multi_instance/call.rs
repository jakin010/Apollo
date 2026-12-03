use apollo_domain::{ItemState, ModelState, TaskState};

use crate::EventKind;

/// What instances did, in order across all of them.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Call {
    CreateTask(String),
    GetTask(String),
    /// With whether it was written.
    SetTaskState(String, TaskState, bool),
    /// With whether the task was still active.
    CancelIfActive(String, bool),
    /// With whether it was written.
    SetItemState(String, usize, ItemState, bool),
    ModelResult(String, usize, String, ModelState),
    /// A batch of scan samples, with whether it was written.
    AppendSamples(String, bool),
    /// A task deleted, with whether this call deleted it.
    Delete(String, bool),
    /// With the new count.
    IncrementAttempts(String, u32),
    /// A claim of the task, with its attempts if it won.
    Claim(String, Option<u32>),
    /// Claims handed back (a graceful stop, or a run stopped for want of a
    /// renewal), with how many were still held.
    Release(u64),
    /// A renewal of this many claims (holdable; not logged).
    Renew(usize),
    /// A takeover's read of candidates (holdable; not logged).
    Claimable,
    /// A finished webhook marked delivered (by its delivery claim's holder).
    WebhookDelivered(String, usize),
    /// Finished webhooks claimed for delivery by a redelivery pass (logged
    /// when any were).
    ClaimWebhooks(Vec<(String, usize)>),
    /// A delivery claim handed back (the delivery failed).
    ReleaseWebhook(String, usize),
    /// A webhook event the sink received.
    Webhook(String, EventKind, TaskState),
    /// A blocklist write to the list, with the version after it.
    BlocklistWrite(String, u64),
    /// A blocklist poll's header read of the list (holdable; not logged).
    BlocklistPoll(String),
}

impl Call {
    /// A renewal of claims, or a hand-back.
    pub(super) fn is_renewal_or_hand_back(&self) -> bool {
        matches!(self, Call::Renew(n) if *n > 0) || matches!(self, Call::Release(_))
    }

    /// A call that keeps, gives back or takes over claims.
    pub(super) fn is_lease_call(&self) -> bool {
        self.is_renewal_or_hand_back() || matches!(self, Call::Claimable | Call::Claim(..))
    }
}
