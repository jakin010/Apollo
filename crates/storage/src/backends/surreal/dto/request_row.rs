use surrealdb::types::SurrealValue;

use apollo_domain::TaskState;
use apollo_domain::privacy::SecretId;

use crate::dto::RequestMatch;
use crate::error::{Result, StorageError};

/// The task a request id belongs to, and what a repeat is compared with.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct RequestRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) kind: String,
    pub(in crate::backends::surreal) state: String,
    pub(in crate::backends::surreal) request_hash: Option<String>,
    pub(in crate::backends::surreal) secret_id: Option<String>,
}

impl RequestRow {
    /// The fields to select, in SurrealQL.
    pub(in crate::backends::surreal) const FIELDS: &str =
        "key, kind, state, request_hash, secret_id";
}

impl TryFrom<RequestRow> for RequestMatch {
    type Error = StorageError;

    fn try_from(row: RequestRow) -> Result<Self> {
        let secret_id = row
            .secret_id
            .map(SecretId::try_from)
            .transpose()
            .map_err(|_| StorageError::unreadable(&row.key, "secret id"))?;
        Ok(Self {
            task_id: row.key,
            kind: row.kind.parse()?,
            deleted: row.state.parse::<TaskState>()? == TaskState::Deleted,
            request_hash: row.request_hash,
            secret_id,
        })
    }
}
