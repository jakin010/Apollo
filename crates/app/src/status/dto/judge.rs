use apollo_engine::{JudgeState, JudgeStatus};
use serde::{Deserialize, Serialize};

/// One configured judge, as this server has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Judge {
    pub name: String,
    /// `ready`, `loading` or `unavailable`.
    pub state: String,
    /// Why it is unavailable.
    pub reason: Option<String>,
    /// `None` while the policy waits for labels or when they failed its check.
    pub policy_revision: Option<String>,
    /// What is likely wrong in the policy.
    pub warnings: Vec<String>,
    /// Its tasks that wait in the database; from an older server, those there
    /// that aren't running.
    #[serde(default)]
    pub queued: usize,
    /// Its waiting and running tasks in the database, which `max_queued`
    /// limits. Unset from older servers.
    #[serde(default)]
    pub unfinished: Option<usize>,
    /// 0 from an older server, which counts none of its tasks.
    #[serde(default)]
    pub max_queued: usize,
    /// Those being judged on this server.
    #[serde(default)]
    pub running: usize,
    /// The tasks failed for their deadline since the server started.
    #[serde(default)]
    pub deadline_misses: u64,
}

impl From<JudgeStatus> for Judge {
    fn from(status: JudgeStatus) -> Self {
        let state = status.state.name().to_string();
        let reason = match status.state {
            JudgeState::Ready | JudgeState::Loading => None,
            JudgeState::Unavailable(reason) => Some(reason),
        };
        Self {
            name: status.name,
            state,
            reason,
            policy_revision: status.policy_revision,
            warnings: status.warnings,
            queued: status.queued,
            unfinished: Some(status.unfinished),
            max_queued: status.max_queued,
            running: status.running,
            deadline_misses: status.deadline_misses,
        }
    }
}
