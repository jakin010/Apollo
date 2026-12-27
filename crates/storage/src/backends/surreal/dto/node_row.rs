use std::time::Duration;

use surrealdb::types::SurrealValue;

use crate::dto::{Node, NodeKind, SeenNode};
use crate::error::{Result, StorageError};

/// A `nodes` record.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct NodeRow {
    name: String,
    kind: String,
    place: String,
    process: String,
    stopped: bool,
    /// Milliseconds since it was last seen, below zero when the database's
    /// clock was set back.
    unseen_ms: i64,
    room: Option<String>,
    version: Option<String>,
    settings_hash: Option<String>,
    address: Option<String>,
    models_json: Option<String>,
}

impl TryFrom<NodeRow> for SeenNode {
    type Error = StorageError;

    fn try_from(row: NodeRow) -> Result<Self> {
        Ok(Self {
            node: Node {
                name: row.name,
                kind: NodeKind::from_columns(&row.kind, &row.place)?,
                process: row.process,
                room: row.room.as_deref().map(serde_json::from_str).transpose()?,
                version: row.version,
                settings_hash: row.settings_hash,
                address: row.address,
                models_json: row.models_json,
            },
            stopped: row.stopped,
            unseen_for: Duration::from_millis(row.unseen_ms.try_into().unwrap_or(0)),
        })
    }
}
