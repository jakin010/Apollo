use crate::judge::JudgeState;

/// One judge's state and its tasks on this instance, for `apollo status`, the
/// metrics and the load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeStatus {
    pub name: String,
    pub state: JudgeState,
    /// The compiled policy's; `None` while the policy waits for labels or
    /// when they failed its check.
    pub policy_revision: Option<String>,
    /// What is likely wrong in the policy; empty without a compiled one.
    pub warnings: Vec<String>,
    /// Its unfinished tasks held here that aren't running, one that is
    /// screening included.
    pub queued: usize,
    /// The most unfinished tasks it may have here, running ones included.
    pub max_queued: usize,
    /// Its tasks being judged: evaluated, or their judgement being stored.
    pub running: usize,
    /// The tasks this instance finished with a judgement since it started.
    pub done: u64,
    /// Those it failed, for their deadline too.
    pub failed: u64,
    /// Those it finished as cancelled.
    pub cancelled: u64,
    /// Those of `failed` that missed their deadline.
    pub deadline_misses: u64,
}
