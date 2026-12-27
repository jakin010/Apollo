use apollo_domain::TaskState;

use crate::dto::EventKind;

/// What instances did, in order across all of them: the new store's calls
/// that write a task, its claims, its event's delivery or the content
/// cache, and the webhooks the sinks took. A call is held (see [`Holds`](super::Holds)) before it
/// runs, with default results, and logged once it has answered without an
/// error.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Call {
    /// With whether it was stored under a claim.
    CreateTask(String, bool),
    /// A read of the task's stored input, the first of its run (holdable; not
    /// logged).
    TaskInput(String),
    /// With whether the task is unfinished with its cancel requested.
    RequestCancel(String, bool),
    /// A batch of step results, with whether it was written.
    WriteBatch(String, bool),
    /// Frames of a scan stored, with whether they were written.
    AppendSamples(String, bool),
    /// With whether it was written.
    FinishTask(String, TaskState, bool),
    /// With whether this call deleted it.
    DeleteTask(String, bool),
    /// The judge tasks of a subject made tombstones (logged when any were).
    FenceSubject(Vec<String>),
    /// A claim of the task, with its attempts if it won.
    Claim(String, Option<u32>),
    /// A claim given back, with whether it was still held.
    Free(String, bool),
    /// A renewal of this many claims (holdable; not logged).
    Renew(usize),
    /// The line's read of what waits (holdable; not logged).
    Waiting,
    /// What the clean-up, the counts and the instance's own row ask in the
    /// background (holdable; not logged).
    Upkeep,
    /// FINISHED events claimed for delivery (logged when any were).
    ClaimEvents(Vec<String>),
    /// A FINISHED event marked delivered, with whether its holder held it.
    MarkDelivered(String, bool),
    /// A delivery claim handed back (the send failed), with whether its
    /// holder held it.
    ReleaseEvent(String, bool),
    /// A webhook event a sink took (holdable before the send).
    Webhook(String, EventKind, TaskState),
    /// A content-cache lookup of this content hash, with whether it hit.
    CacheLookup(String, bool),
    /// A value of the task stored in the content cache, with whether it was
    /// written.
    CacheStore(String, bool),
    /// A read of the task's sources and their copies, which a judge makes
    /// before it finishes (holdable; not logged).
    TaskRefs(String),
    /// A read of this blocklist's header, which every load and sync pass of
    /// the list starts with (holdable; not logged).
    BlocklistHeader(String),
}

impl Call {
    /// The task the call is about, if it is about one.
    pub(super) fn task(&self) -> Option<&str> {
        match self {
            Call::CreateTask(id, _)
            | Call::TaskInput(id)
            | Call::Free(id, _)
            | Call::RequestCancel(id, _)
            | Call::WriteBatch(id, _)
            | Call::AppendSamples(id, _)
            | Call::FinishTask(id, ..)
            | Call::DeleteTask(id, _)
            | Call::Claim(id, _)
            | Call::MarkDelivered(id, _)
            | Call::ReleaseEvent(id, _)
            | Call::Webhook(id, ..)
            | Call::CacheStore(id, _)
            | Call::TaskRefs(id) => Some(id),
            Call::Renew(_)
            | Call::Waiting
            | Call::Upkeep
            | Call::ClaimEvents(_)
            | Call::FenceSubject(_)
            | Call::CacheLookup(..)
            | Call::BlocklistHeader(_) => None,
        }
    }

    /// Whether `task` was written, fenced, claimed or delivered by this call:
    /// a create, or a write, fence, claim or delivery that landed.
    pub(super) fn changed(&self, task: &str) -> bool {
        let landed = match self {
            Call::CreateTask(..) => true,
            Call::RequestCancel(_, written)
            | Call::WriteBatch(_, written)
            | Call::AppendSamples(_, written)
            | Call::FinishTask(_, _, written)
            | Call::DeleteTask(_, written)
            | Call::MarkDelivered(_, written)
            | Call::CacheStore(_, written) => *written,
            Call::Claim(_, attempts) => attempts.is_some(),
            Call::ClaimEvents(ids) | Call::FenceSubject(ids) => {
                return ids.iter().any(|id| id == task);
            }
            Call::TaskInput(_)
            | Call::Free(..)
            | Call::Renew(_)
            | Call::Waiting
            | Call::Upkeep
            | Call::ReleaseEvent(..)
            | Call::Webhook(..)
            | Call::CacheLookup(..)
            | Call::TaskRefs(_)
            | Call::BlocklistHeader(_) => false,
        };
        landed && self.task() == Some(task)
    }
}
