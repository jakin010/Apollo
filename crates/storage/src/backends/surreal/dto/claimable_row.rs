use surrealdb::types::SurrealValue;

use apollo_domain::subject::JudgeName;

use crate::dto::Claimable;
use crate::error::{Result, StorageError};

/// A task a claim may take, as `claimable_tasks` selects it (`key` is the
/// record's key, `state` the state its claimer is told).
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct ClaimableRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) created_at: i64,
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) judge: Option<String>,
    pub(in crate::backends::surreal) class: String,
    pub(in crate::backends::surreal) abandoned_pin: Option<String>,
    pub(in crate::backends::surreal) pinned_here: bool,
    pub(in crate::backends::surreal) past_deadline: bool,
    pub(in crate::backends::surreal) half_grace: bool,
    pub(in crate::backends::surreal) stale: bool,
}

impl TryFrom<ClaimableRow> for Claimable {
    type Error = StorageError;

    fn try_from(row: ClaimableRow) -> Result<Self> {
        Ok(Self {
            id: row.key,
            state: row.state.parse()?,
            created_at: row.created_at,
            kind: row.kind.parse()?,
            judge: row.judge.map(JudgeName::try_from).transpose()?,
            class: row.class.parse()?,
            abandoned_pin: row.abandoned_pin,
            pinned_here: row.pinned_here,
            past_deadline: row.past_deadline,
            half_grace: row.half_grace,
            stale: row.stale,
        })
    }
}
