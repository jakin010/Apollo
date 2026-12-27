use apollo_domain::judgement::Judgement;
use apollo_domain::{TaskError, TaskState};

use crate::error::Result;
use crate::ext::TaskErrorExt;

/// How a task ends, and what must still hold for it to end so.
#[derive(Debug, Clone, PartialEq)]
pub struct Finish {
    /// `Completed`, `Failed` or `Cancelled`.
    pub state: TaskState,
    pub error: Option<TaskError>,
    pub threshold_version: Option<u64>,
    /// What a Judge task concluded.
    pub judgement: Option<Judgement>,
    /// How many copies of its sources the judgement used: the finish applies
    /// only while the task still has exactly as many. `None` doesn't look.
    pub copies: Option<u32>,
    /// Apply only while no cancel is requested.
    pub unless_cancelled: bool,
    /// Apply only while the claim has run out, by the database's clock: a
    /// holder that renewed it keeps its task.
    pub if_lapsed: bool,
}

impl Finish {
    /// A finish as `state` with nothing else to store and no condition.
    pub fn new(state: TaskState) -> Self {
        Self {
            state,
            error: None,
            threshold_version: None,
            judgement: None,
            copies: None,
            unless_cancelled: false,
            if_lapsed: false,
        }
    }

    pub(crate) fn error_json(&self) -> Result<Option<String>> {
        self.error.as_ref().map(TaskError::to_json).transpose()
    }

    pub(crate) fn judgement_json(&self) -> Result<Option<String>> {
        Ok(self
            .judgement
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?)
    }
}
