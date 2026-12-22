use surrealdb::types::SurrealValue;

use apollo_domain::TaskState;
use apollo_domain::task::{RunProfile, TaskKind};

use crate::dto::SourceHead;
use crate::error::{Result, StorageError};

/// The fields of a `tasks` record a [`SourceHead`] is read from, and the
/// stored input of a Classify task that isn't deleted.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct SourceHeadRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) owner: Option<String>,
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) profile: String,
    pub(in crate::backends::surreal) spec_json: Option<String>,
}

impl TryFrom<SourceHeadRow> for SourceHead {
    type Error = StorageError;

    fn try_from(row: SourceHeadRow) -> Result<Self> {
        Ok(Self {
            owner: row.owner,
            kind: row.kind.parse::<TaskKind>()?,
            state: row.state.parse::<TaskState>()?,
            profile: row.profile.parse::<RunProfile>()?,
            modality: Self::modality_from_stored(&row.key, row.spec_json.as_deref())?,
            id: row.key,
        })
    }
}
