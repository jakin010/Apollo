use std::time::Duration;

use async_trait::async_trait;

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::NodeRow;
use crate::dto::{Node, NodeKind, SeenNode};
use crate::error::Result;
use crate::ext::IndexedResultsExt;
use crate::store::NodeStore;

/// Makes the record of a machine, or takes it over. Run by
/// [`SurrealStorage::write_node`], like the other two.
macro_rules! upsert {
    () => {
        "UPSERT $id SET name = $name, kind = $kind, place = $place, process = $process,
             room = $room, version = $version, settings_hash = $settings_hash,
             address = $address, models_json = $models_json, stopped = false,
             last_seen = time::now() RETURN NONE;"
    };
}

const JOIN: &str = concat!(
    "{ LET $id = type::record('nodes', $name); ",
    upsert!(),
    " RETURN true; }"
);

const PUT_MAIN: &str = concat!(
    "{ LET $id = type::record('nodes', $name);
       IF $id.stopped = true AND $id.process = $process { RETURN false }; ",
    upsert!(),
    " RETURN true; }"
);

const PUT_HELPER: &str = "{
    LET $written = (UPDATE type::record('nodes', $name) SET place = $place, room = $room,
            version = $version, settings_hash = $settings_hash, address = $address,
            models_json = $models_json, last_seen = time::now()
        WHERE kind = $kind AND process = $process AND stopped = false RETURN VALUE name);
    RETURN array::len($written) > 0;
}";

impl SurrealStorage {
    /// Runs `sql`, one block, with what `node` says. Returns whether it wrote
    /// the record.
    async fn write_node(&self, sql: &'static str, node: &Node) -> Result<bool> {
        let (kind, place) = node.kind.columns();
        let room = node.room_json()?;
        let written = retry_conflicts(|| async {
            self.db
                .query(sql)
                .bind(("name", node.name.clone()))
                .bind(("kind", kind))
                .bind(("place", place.clone()))
                .bind(("process", node.process.clone()))
                .bind(("room", room.clone()))
                .bind(("version", node.version.clone()))
                .bind(("settings_hash", node.settings_hash.clone()))
                .bind(("address", node.address.clone()))
                .bind(("models_json", node.models_json.clone()))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }
}

#[async_trait]
impl NodeStore for SurrealStorage {
    async fn put_node(&self, node: &Node) -> Result<bool> {
        node.check()?;
        let sql = match node.kind {
            NodeKind::Main => PUT_MAIN,
            NodeKind::Helper { .. } => PUT_HELPER,
        };
        self.write_node(sql, node).await
    }

    async fn join_node(&self, node: &Node) -> Result<()> {
        node.check_join()?;
        self.write_node(JOIN, node).await?;
        Ok(())
    }

    async fn stop_node(&self, name: &str, process: &str) -> Result<bool> {
        let stopped: Option<String> = retry_conflicts(|| async {
            self.db
                .query(
                    "UPDATE type::record('nodes', $name)
                     SET stopped = true, room = NONE, last_seen = time::now()
                     WHERE process = $process RETURN VALUE name",
                )
                .bind(("name", name.to_string()))
                .bind(("process", process.to_string()))
                .await?
                .take(0)
        })
        .await?;
        Ok(stopped.is_some())
    }

    async fn nodes(&self) -> Result<Vec<SeenNode>> {
        let rows: Vec<NodeRow> = self
            .db
            .query(
                "SELECT name, kind, place, process, stopped,
                     IF type::is_datetime(last_seen) {
                         time::millis(time::now()) - time::millis(last_seen)
                     } AS unseen_ms,
                     room, version, settings_hash, address, models_json
                 FROM nodes ORDER BY name",
            )
            .await?
            .take_rows(0)?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    async fn check_form(&self) -> Result<()> {
        self.form(&self.tables().await?).await?;
        Ok(())
    }

    async fn remove_old_nodes(&self) -> Result<u64> {
        let kept_for: Duration = Node::KEPT_FOR;
        let removed: Vec<String> = retry_conflicts(|| async {
            self.db
                .query(
                    "DELETE nodes WHERE last_seen < time::now() - $kept_for
                     RETURN VALUE $before.name",
                )
                .bind(("kept_for", kept_for))
                .await?
                .take(0)
        })
        .await?;
        Ok(removed.len() as u64)
    }
}
