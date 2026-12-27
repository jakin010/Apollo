use std::time::Duration;

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::SqliteStorage;
use super::clock::now_ms;
use super::sqlite_storage::read_form;
use crate::dto::{Node, NodeKind, SeenNode};
use crate::error::Result;
use crate::store::NodeStore;

/// Makes the row of a machine, or takes it over. Run by
/// [`SqliteStorage::write_node`], like the other two.
macro_rules! upsert {
    () => {
        concat!(
            "INSERT INTO nodes (name, kind, place, process, room, version, settings_hash, address,
                                models_json, stopped, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ",
            now_ms!(),
            ")
             ON CONFLICT(name) DO UPDATE SET kind = excluded.kind, place = excluded.place,
                process = excluded.process, room = excluded.room, version = excluded.version,
                settings_hash = excluded.settings_hash, address = excluded.address,
                models_json = excluded.models_json, stopped = 0, last_seen = excluded.last_seen"
        )
    };
}

const JOIN: &str = upsert!();

const PUT_MAIN: &str = concat!(
    upsert!(),
    " WHERE nodes.stopped = 0 OR nodes.process <> excluded.process"
);

const PUT_HELPER: &str = concat!(
    "UPDATE nodes SET place = ?3, room = ?5, version = ?6, settings_hash = ?7, address = ?8,
        models_json = ?9, last_seen = ",
    now_ms!(),
    " WHERE name = ?1 AND kind = ?2 AND process = ?4 AND stopped = 0"
);

impl SqliteStorage {
    /// Runs `sql` with what `node` says as the parameters ?1 to ?9. Returns
    /// whether it wrote a row.
    async fn write_node(&self, sql: &'static str, node: &Node) -> Result<bool> {
        let (kind, place) = node.kind.columns();
        let written = sqlx::query(sql)
            .bind(&node.name)
            .bind(kind)
            .bind(place)
            .bind(&node.process)
            .bind(node.room_json()?)
            .bind(&node.version)
            .bind(&node.settings_hash)
            .bind(&node.address)
            .bind(&node.models_json)
            .execute(&self.pool)
            .await?;
        Ok(written.rows_affected() > 0)
    }
}

#[async_trait]
impl NodeStore for SqliteStorage {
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
        let stopped = sqlx::query(concat!(
            "UPDATE nodes SET stopped = 1, room = NULL, last_seen = ",
            now_ms!(),
            " WHERE name = ? AND process = ?"
        ))
        .bind(name)
        .bind(process)
        .execute(&self.pool)
        .await?;
        Ok(stopped.rows_affected() > 0)
    }

    async fn nodes(&self) -> Result<Vec<SeenNode>> {
        let rows = sqlx::query(concat!(
            "SELECT name, kind, place, process, stopped, ",
            now_ms!(),
            " - last_seen AS unseen_ms, room, version, settings_hash, address, models_json
             FROM nodes ORDER BY name"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(node_from).collect()
    }

    async fn check_form(&self) -> Result<()> {
        read_form(&mut *self.pool.acquire().await?).await?;
        Ok(())
    }

    async fn remove_old_nodes(&self) -> Result<u64> {
        let removed = sqlx::query(concat!(
            "DELETE FROM nodes WHERE last_seen < ",
            now_ms!(),
            " - ?"
        ))
        .bind(Node::KEPT_FOR.as_millis() as i64)
        .execute(&self.pool)
        .await?;
        Ok(removed.rows_affected())
    }
}

fn node_from(row: &SqliteRow) -> Result<SeenNode> {
    let kind: String = row.try_get("kind")?;
    let place: String = row.try_get("place")?;
    let room: Option<String> = row.try_get("room")?;
    let unseen_ms: i64 = row.try_get("unseen_ms")?;
    Ok(SeenNode {
        node: Node {
            name: row.try_get("name")?,
            kind: NodeKind::from_columns(&kind, &place)?,
            process: row.try_get("process")?,
            room: room.as_deref().map(serde_json::from_str).transpose()?,
            version: row.try_get("version")?,
            settings_hash: row.try_get("settings_hash")?,
            address: row.try_get("address")?,
            models_json: row.try_get("models_json")?,
        },
        stopped: row.try_get("stopped")?,
        // Below zero when the database's clock was set back.
        unseen_for: Duration::from_millis(unseen_ms.try_into().unwrap_or(0)),
    })
}
