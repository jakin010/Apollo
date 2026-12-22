use apollo_domain::task::{RunProfile, TaskKind};
use apollo_domain::{Input, Modality, TaskState};

use super::TaskSpec;
use crate::error::Result;

/// What decides whether a stored task can be a source of a Judge task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHead {
    pub id: String,
    pub owner: Option<String>,
    pub kind: TaskKind,
    pub state: TaskState,
    pub profile: RunProfile,
    /// Of the task's input; `None` for a judge task and for a tombstone.
    pub modality: Option<Modality>,
}

impl SourceHead {
    /// The modality of the stored `spec_json` of the task `task_id`. The input
    /// itself, which can hold a URL or a path, goes no further.
    pub(crate) fn modality_from_stored(
        task_id: &str, spec_json: Option<&str>,
    ) -> Result<Option<Modality>> {
        let spec = spec_json
            .map(|json| TaskSpec::from_stored(task_id, json))
            .transpose()?;
        Ok(spec
            .as_ref()
            .and_then(TaskSpec::as_input)
            .map(Input::modality))
    }
}
