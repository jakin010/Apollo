use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::task::ParseStateError;

/// Lifecycle state of one (item, model) unit of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelState {
    Queued,
    Processing,
    Done,
    Failed,
    /// Not run because an earlier pipeline step's gate fired.
    Skipped,
}

impl ModelState {
    /// The stable lowercase token used to persist this state.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelState::Queued => "queued",
            ModelState::Processing => "processing",
            ModelState::Done => "done",
            ModelState::Failed => "failed",
            ModelState::Skipped => "skipped",
        }
    }
}

impl FromStr for ModelState {
    type Err = ParseStateError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => ModelState::Queued,
            "processing" => ModelState::Processing,
            "done" => ModelState::Done,
            "failed" => ModelState::Failed,
            "skipped" => ModelState::Skipped,
            _ => {
                return Err(ParseStateError::new("model", s));
            }
        })
    }
}
