use surrealdb::types::SurrealValue;

use apollo_domain::subject::JudgeName;

use crate::dto::{HeldClaim, LapsedTask, OverdueTask};
use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;

/// A held task, as a page of the clean-up selects it (`task_id` is the record's
/// key).
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct FoundClaimRow {
    pub(in crate::backends::surreal) task_id: String,
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) judge: Option<String>,
    pub(in crate::backends::surreal) revision: String,
    pub(in crate::backends::surreal) place: String,
    pub(in crate::backends::surreal) claim: String,
    pub(in crate::backends::surreal) claimed_by: Option<String>,
    pub(in crate::backends::surreal) attempts: i64,
    pub(in crate::backends::surreal) started: bool,
    pub(in crate::backends::surreal) progressed: bool,
}

impl TryFrom<FoundClaimRow> for HeldClaim {
    type Error = StorageError;

    fn try_from(row: FoundClaimRow) -> Result<Self> {
        Ok(Self {
            task_id: row.task_id,
            token: row.claim,
            // A claim must be freed whoever held it.
            holder: row.claimed_by.and_then(|holder| holder.parse().ok()),
            place: row.place.parse()?,
            attempts: row.attempts.stored()?,
            started: row.started,
            progressed: row.progressed,
        })
    }
}

impl TryFrom<FoundClaimRow> for LapsedTask {
    type Error = StorageError;

    fn try_from(mut row: FoundClaimRow) -> Result<Self> {
        Ok(Self {
            kind: row.kind.parse()?,
            judge: row.judge.take().map(JudgeName::try_from).transpose()?,
            revision: std::mem::take(&mut row.revision),
            claim: row.try_into()?,
        })
    }
}

impl TryFrom<FoundClaimRow> for OverdueTask {
    type Error = StorageError;

    fn try_from(row: FoundClaimRow) -> Result<Self> {
        Ok(Self::Held(row.try_into()?))
    }
}
