use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{
    ErrorKind, RequestKey, RunProfile, StepResult, TaskError, TaskKind, TaskState, WorkClass,
};
use crate::judgement::Judgement;
use crate::place::Place;
use crate::plan::StepName;
use crate::subject::{FieldName, JudgeName};

/// The longest a `Classify` may wait for its task (`wait_seconds`).
pub const MAX_WAIT_SECONDS: u32 = 300;

/// A submitted unit of work: a plan run over an input, or a judge over a
/// subject, with a result per step and unit.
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
    #[serde(default)]
    pub class: WorkClass,
    /// Where its next unfinished stage may run.
    #[serde(default)]
    pub place: Place,
    /// The judge a Judge task runs.
    pub judge: Option<JudgeName>,
    /// Unix seconds: its end time. A task that has not finished by then
    /// fails.
    pub deadline_at: Option<i64>,
    /// The client's metadata, echoed back on the task and in webhooks.
    pub metadata: BTreeMap<String, String>,
    /// One per step and unit, in plan order.
    pub results: Vec<StepResult>,
    /// The names behind `Unit::Field` in the results, by index: the policy's
    /// `fields`. Empty for Classify, and not a column.
    #[serde(default)]
    pub field_names: Vec<FieldName>,
    /// What a Judge task concluded.
    pub judgement: Option<Judgement>,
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
    /// A freshly submitted interactive task: queued, with no results,
    /// metadata, idempotency key, judge or deadline, at any place (set those fields directly
    /// if needed). Storage fills in the timestamps.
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
            class: WorkClass::default(),
            place: Place::default(),
            judge: None,
            deadline_at: None,
            metadata: BTreeMap::new(),
            results: Vec::new(),
            field_names: Vec::new(),
            judgement: None,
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

    /// Why the task failed once its end time passed: that it waited too long
    /// while it is queued, else that it was cut off. Every instance gives the
    /// same text for the same state. The length it names is counted from
    /// `created_at`, which the submitting process's clock set, to
    /// `deadline_at`, which the database's did, so it can be off by a second
    /// and by the difference between the clocks.
    pub fn deadline_error(&self) -> TaskError {
        match self.state {
            TaskState::Queued => self.waited_out_error(),
            _ => self.cut_off_error(),
        }
    }

    /// Why the task failed when its end time passed while it waited.
    pub fn waited_out_error(&self) -> TaskError {
        if self.kind == TaskKind::Judge {
            return self.judge_deadline_error();
        }
        let length = self.deadline_at.map_or_else(
            || "until its end time".to_string(),
            |at| {
                let secs = at.saturating_sub(self.created_at).max(1);
                // `created_at` is rounded down and `deadline_at` to the
                // nearest second, so a wait of 24 h can count one more.
                let secs = if secs > 60 && secs % 60 == 1 {
                    secs - 1
                } else {
                    secs
                };
                match secs {
                    secs if secs % 3600 == 0 => format!("{} h", secs / 3600),
                    secs if secs % 60 == 0 => format!("{} min", secs / 60),
                    secs => format!("{secs} s"),
                }
            },
        );
        let place = self
            .place
            .name()
            .map(|name| format!(" for `{name}`"))
            .unwrap_or_default();
        TaskError::new(ErrorKind::WaitExpired, format!("waited {length}{place}"))
    }

    /// Why the task failed when its end time passed while it ran.
    pub fn cut_off_error(&self) -> TaskError {
        if self.kind == TaskKind::Judge {
            return self.judge_deadline_error();
        }
        let place = self
            .place
            .name()
            .map(|name| format!(" at `{name}`"))
            .unwrap_or_default();
        TaskError::new(
            ErrorKind::WaitExpired,
            format!("cut off at its end time{place}"),
        )
    }

    fn judge_deadline_error(&self) -> TaskError {
        let length = self
            .deadline_at
            .map(|at| format!(" of {} s", at.saturating_sub(self.created_at).max(1)))
            .unwrap_or_default();
        let judge = self
            .judge
            .as_ref()
            .map(|judge| format!(" for judge `{judge}`"))
            .unwrap_or_default();
        TaskError::new(
            ErrorKind::Timeout,
            format!("the deadline{length}{judge} passed"),
        )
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
            class,
            place,
            judge,
            deadline_at,
            metadata,
            results,
            field_names,
            judgement,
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
            .field("class", class)
            .field("place", &format_args!("{place}"))
            .field("judge", judge)
            .field("deadline_at", deadline_at)
            .field("metadata", &metadata.len())
            .field("results", results)
            .field("field_names", field_names)
            .field("judgement", judgement)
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
