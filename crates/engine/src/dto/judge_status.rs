use crate::judge::JudgeState;

/// One judge's state and its tasks, for `apollo status`, the metrics and the
/// load. `queued` and `unfinished` are of the whole database, as last counted;
/// the other numbers are of this instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeStatus {
    pub name: String,
    pub state: JudgeState,
    /// The compiled policy's; `None` while the policy waits for labels or
    /// when they failed its check.
    pub policy_revision: Option<String>,
    /// What is likely wrong in the policy; empty without a compiled one.
    pub warnings: Vec<String>,
    /// Its tasks that wait: nobody holds them.
    pub queued: usize,
    /// Its waiting tasks and those that some instance holds.
    pub unfinished: usize,
    /// The limit on `unfinished`.
    pub max_queued: usize,
    /// Its tasks being judged here: evaluated, or their judgement being stored.
    /// One whose texts are still being screened isn't in it.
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
