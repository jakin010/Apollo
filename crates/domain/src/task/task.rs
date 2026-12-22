use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{RequestKey, RunProfile, StepResult, TaskError, TaskKind, TaskState};
use crate::plan::StepName;

/// The longest a `Classify` may wait for its task (`wait_seconds`).
pub const MAX_WAIT_SECONDS: u32 = 300;

/// A submitted unit of work: one plan revision run over the task's input,
/// with a result per step and unit.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub kind: TaskKind,
    pub state: TaskState,
    /// Subject (`sub` claim) of the token that submitted the task; `None`
    /// when it was submitted with authentication disabled.
    pub owner: Option<String>,
    /// The client's idempotency key.
    pub request_id: Option<String>,
    /// Lowercase-hex BLAKE3 of the canonical request, which tells a repeat
    /// of the request from a conflicting one.
    pub request_hash: Option<String>,
    /// The hash of the compiled plan the task runs.
    pub revision: String,
    pub profile: RunProfile,
    /// The client's metadata, echoed back on the task and in webhooks.
    pub metadata: BTreeMap<String, String>,
    /// One per step and unit, in plan order.
    pub results: Vec<StepResult>,
    /// The step whose `stop_if` gate fired, skipping the later stages.
    pub stopped_by: Option<StepName>,
    /// The version of the thresholds `triggered` and segments were worked
    /// out with; stored when the task finishes.
    pub threshold_version: Option<u64>,
    /// Why the task failed as a whole (a step's own failure is on its
    /// result).
    pub error: Option<TaskError>,
    /// Times an instance took the task over after another lost its lease
    /// (the `tasks.attempts` column). A step's transient retries are on its
    /// result.
    pub attempts: u32,
    /// Unix seconds, set by storage.
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
}

impl Task {
    /// A freshly submitted task: queued, with no results, metadata or
    /// idempotency key (set those fields directly if needed). Storage fills
    /// in the timestamps.
    pub fn new(
        id: impl Into<String>, kind: TaskKind, revision: impl Into<String>, profile: RunProfile,
        owner: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            state: TaskState::Queued,
            owner,
            request_id: None,
            request_hash: None,
            revision: revision.into(),
            profile,
            metadata: BTreeMap::new(),
            results: Vec::new(),
            stopped_by: None,
            threshold_version: None,
            error: None,
            attempts: 0,
            created_at: 0,
            updated_at: 0,
            finished_at: None,
        }
    }

    /// The idempotency key, when the client gave a request id.
    pub fn request_key(&self) -> Option<RequestKey> {
        self.request_id
            .as_ref()
            .map(|request_id| RequestKey::new(self.owner.clone(), request_id.clone()))
    }
}

// Metadata is the caller's, its keys too: only the number of entries is shown.
impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            kind,
            state,
            owner,
            request_id,
            request_hash,
            revision,
            profile,
            metadata,
            results,
            stopped_by,
            threshold_version,
            error,
            attempts,
            created_at,
            updated_at,
            finished_at,
        } = self;
        f.debug_struct("Task")
            .field("id", id)
            .field("kind", kind)
            .field("state", state)
            .field("owner", owner)
            .field("request_id", request_id)
            .field("request_hash", request_hash)
            .field("revision", revision)
            .field("profile", profile)
            .field("metadata", &metadata.len())
            .field("results", results)
            .field("stopped_by", stopped_by)
            .field("threshold_version", threshold_version)
            .field("error", error)
            .field("attempts", attempts)
            .field("created_at", created_at)
            .field("updated_at", updated_at)
            .field("finished_at", finished_at)
            .finish()
    }
}
