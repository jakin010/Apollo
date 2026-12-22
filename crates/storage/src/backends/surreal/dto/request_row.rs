use surrealdb::types::SurrealValue;

use crate::dto::RequestMatch;

/// The task a request id belongs to, and the request's hash.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct RequestRow {
    pub(in crate::backends::surreal) key: String,
    pub(in crate::backends::surreal) request_hash: Option<String>,
}

impl From<RequestRow> for RequestMatch {
    fn from(row: RequestRow) -> Self {
        Self {
            task_id: row.key,
            request_hash: row.request_hash,
        }
    }
}
