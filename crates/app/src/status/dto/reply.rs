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
