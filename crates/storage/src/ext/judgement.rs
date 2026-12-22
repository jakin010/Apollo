use apollo_domain::judgement::Judgement;

use crate::error::{Result, StorageError};

pub(crate) trait JudgementExt: Sized {
    /// The stored `judgement_json` of the task `task_id` read back.
    fn from_stored(task_id: &str, json: &str) -> Result<Self>;
}

impl JudgementExt for Judgement {
    fn from_stored(task_id: &str, json: &str) -> Result<Self> {
        serde_json::from_str(json).map_err(|_| StorageError::unreadable(task_id, "judgement"))
    }
}
