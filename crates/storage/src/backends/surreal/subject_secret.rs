use std::time::{Duration, SystemTime};

use async_trait::async_trait;

use apollo_domain::SystemTimeExt;
use apollo_domain::privacy::SecretId;

use super::SurrealStorage;
use super::conflict::{jitter_ms, retry_conflicts};
use crate::error::{Result, StorageError};
use crate::store::SubjectSecretStore;

#[async_trait]
impl SubjectSecretStore for SurrealStorage {
    async fn secret_id(&self) -> Result<Option<SecretId>> {
        let id: Option<String> = self
            .db
            .query("SELECT VALUE key_id FROM ONLY type::record('subject_secret', 'current')")
            .await?
            .take(0)?;
        id.map(SecretId::try_from)
            .transpose()
            .map_err(|_| StorageError::unreadable_subject_secret_id())
    }

    async fn publish_secret_id(&self, id: &SecretId, node: &str) -> Result<SecretId> {
        // CREATE on the one record id is the set-if-absent.
        let mut tries = 0;
        loop {
            let created = self
                .db
                .query(
                    "CREATE type::record('subject_secret', 'current')
                     SET key_id = $key_id, created_by = $node, created_at = $ts
                     RETURN NONE",
                )
                .bind(("key_id", id.as_str().to_string()))
                .bind(("node", node.to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await
                .and_then(surrealdb::IndexedResults::check);
            let Err(e) = created else {
                return Ok(id.clone());
            };
            // Stored first by another ("already exists", or a failed commit
            // when the two overlapped), or ours went through and its answer
            // was lost: look.
            if let Some(stored) = self.secret_id().await? {
                return Ok(stored);
            }
            tries += 1;
            if tries == 6 {
                return Err(e.into());
            }
            tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
        }
    }

    async fn replace_secret_id(&self, id: &SecretId, node: &str) -> Result<()> {
        retry_conflicts(|| async {
            self.db
                .query(
                    "UPSERT type::record('subject_secret', 'current')
                     SET key_id = $key_id, created_by = $node, created_at = $ts
                     RETURN NONE",
                )
                .bind(("key_id", id.as_str().to_string()))
                .bind(("node", node.to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }
}
