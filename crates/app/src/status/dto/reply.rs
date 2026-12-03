use serde::{Deserialize, Serialize};

use crate::status::{DrainOutcome, ReloadOutcome, StatusReport};

/// What the socket sends: a report, reload or drain outcome, or why there
/// is none.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Reply {
    pub status: Option<StatusReport>,
    #[serde(default)]
    pub reload: Option<ReloadOutcome>,
    #[serde(default)]
    pub drain: Option<DrainOutcome>,
    pub error: Option<String>,
}

impl From<anyhow::Result<StatusReport>> for Reply {
    fn from(report: anyhow::Result<StatusReport>) -> Self {
        match report {
            Ok(status) => Self {
                status: Some(status),
                ..Default::default()
            },
            Err(e) => e.into(),
        }
    }
}

impl From<anyhow::Result<ReloadOutcome>> for Reply {
    fn from(outcome: anyhow::Result<ReloadOutcome>) -> Self {
        match outcome {
            Ok(outcome) => Self {
                reload: Some(outcome),
                ..Default::default()
            },
            Err(e) => e.into(),
        }
    }
}

impl From<DrainOutcome> for Reply {
    fn from(outcome: DrainOutcome) -> Self {
        Self {
            drain: Some(outcome),
            ..Default::default()
        }
    }
}

impl From<anyhow::Error> for Reply {
    fn from(e: anyhow::Error) -> Self {
        Self {
            error: Some(format!("{e:#}")),
            ..Default::default()
        }
    }
}
