use crate::judge::JudgeState;

/// One judge's state, for `apollo status` and the metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeStatus {
    pub name: String,
    pub state: JudgeState,
    /// The compiled policy's; `None` while the policy waits for labels or
    /// when they failed its check.
    pub policy_revision: Option<String>,
    /// What is likely wrong in the policy; empty without a compiled one.
    pub warnings: Vec<String>,
}
