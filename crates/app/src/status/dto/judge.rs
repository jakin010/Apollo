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
}

impl From<JudgeStatus> for Judge {
    fn from(status: JudgeStatus) -> Self {
        let (state, reason) = match status.state {
            JudgeState::Ready => ("ready", None),
            JudgeState::Loading => ("loading", None),
            JudgeState::Unavailable(reason) => ("unavailable", Some(reason)),
        };
        Self {
            name: status.name,
            state: state.to_string(),
            reason,
            policy_revision: status.policy_revision,
            warnings: status.warnings,
        }
    }
}
