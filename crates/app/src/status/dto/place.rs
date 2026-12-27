use apollo_engine::PlaceStatus;
use serde::{Deserialize, Serialize};

/// What waits at one place in the database, whichever server accepted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Place {
    pub name: String,
    pub interactive: usize,
    /// Bulk Classify tasks and judge tasks.
    pub bulk: usize,
    /// How long ago the oldest of them was accepted, in whole seconds; `None`
    /// when nothing waits.
    pub oldest_secs: Option<u64>,
}

impl From<PlaceStatus> for Place {
    fn from(status: PlaceStatus) -> Self {
        Self {
            name: status.name.to_string(),
            interactive: status.interactive,
            bulk: status.bulk,
            oldest_secs: status.oldest_age.map(|age| age.as_secs()),
        }
    }
}
