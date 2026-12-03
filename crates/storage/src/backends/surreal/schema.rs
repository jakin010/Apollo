use super::SurrealStorage;
use super::conflict::retry_conflicts;
use crate::error::Result;

/// The shared auth tables: the public key (one record, `auth_key:current`)
/// and the token revocations (`revocation:[kind, value]`).
macro_rules! auth_schema {
    () => {
        "
    DEFINE TABLE IF NOT EXISTS auth_key SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS revocation SCHEMALESS;"
    };
}

/// Idempotent schema: schemaless tables plus the indexes the queries rely on.
/// `IF NOT EXISTS` makes re-running a no-op.
const SCHEMA: &str = concat!(
    auth_schema!(),
    "
    DEFINE TABLE IF NOT EXISTS task SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS item SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS model_result SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS frame SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS cache SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS url_cache SCHEMALESS;
    DEFINE INDEX IF NOT EXISTS task_state ON TABLE task FIELDS state;
    DEFINE INDEX IF NOT EXISTS task_created ON TABLE task FIELDS created_at;
    DEFINE INDEX IF NOT EXISTS task_request ON TABLE task FIELDS request_id;
    DEFINE INDEX IF NOT EXISTS item_task ON TABLE item FIELDS task_id;
    DEFINE INDEX IF NOT EXISTS item_state ON TABLE item FIELDS state;
    DEFINE INDEX IF NOT EXISTS item_webhook ON TABLE item FIELDS webhook_delivered, state;
    DEFINE INDEX IF NOT EXISTS mr_item ON TABLE model_result FIELDS task_id, item_idx;
    DEFINE INDEX IF NOT EXISTS frame_key ON TABLE frame FIELDS task_id, item_idx, label;
    DEFINE INDEX IF NOT EXISTS cache_content ON TABLE cache FIELDS content_hash;
    DEFINE INDEX IF NOT EXISTS url_cache_content ON TABLE url_cache FIELDS content_hash;
    DEFINE TABLE IF NOT EXISTS pdq_list SCHEMALESS;
    DEFINE TABLE IF NOT EXISTS pdq_entry SCHEMALESS;
    DEFINE INDEX IF NOT EXISTS pdq_entry_version ON TABLE pdq_entry FIELDS list, version, hash;
    DEFINE INDEX IF NOT EXISTS pdq_entry_reference ON TABLE pdq_entry FIELDS list, reference;
    DEFINE TABLE IF NOT EXISTS migration SCHEMALESS;
"
);

/// Clear the reference of tombstones written before removals dropped it,
/// once: `migration:tombstone_references` records that it ran, so later
/// starts don't read every `pdq_entry` record again. The update is
/// idempotent, so stopping between it and the record only means it runs
/// again on the next start.
const CLEAR_TOMBSTONE_REFERENCES: &str = "
    IF !(SELECT VALUE done FROM ONLY migration:tombstone_references) {
        UPDATE pdq_entry SET reference = NONE WHERE removed = true AND reference != NONE
            RETURN NONE;
        UPSERT migration:tombstone_references SET done = true RETURN NONE;
    };
";

impl SurrealStorage {
    /// Define the shared auth tables only (for the CLI, which runs no full
    /// migration).
    pub(crate) async fn define_auth_tables(&self) -> Result<()> {
        retry_conflicts(|| async {
            self.db
                .query(auth_schema!())
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }

    pub(super) async fn surreal_migrate(&self) -> Result<()> {
        // Instances starting together on a new database define the schema at
        // the same moment, and SurrealDB refuses some of them with a write
        // conflict: try again, a little later.
        retry_conflicts(|| async {
            self.db
                .query(SCHEMA)
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        retry_conflicts(|| async {
            self.db
                .query(CLEAR_TOMBSTONE_REFERENCES)
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }
}
