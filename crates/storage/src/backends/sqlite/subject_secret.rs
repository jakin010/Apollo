use std::time::SystemTime;

use async_trait::async_trait;

use apollo_domain::SystemTimeExt;
use apollo_domain::privacy::SecretId;

use super::SqliteStorage;
use crate::error::{Result, StorageError};
use crate::store::SubjectSecretStore;

#[async_trait]
impl SubjectSecretStore for SqliteStorage {
    async fn secret_id(&self) -> Result<Option<SecretId>> {
        let id: Option<String> =
            sqlx::query_scalar("SELECT key_id FROM subject_secret WHERE slot = 'current'")
                .fetch_optional(&self.pool)
                .await?;
        id.map(SecretId::try_from)
            .transpose()
            .map_err(|_| StorageError::unreadable_subject_secret_id())
    }

    async fn publish_secret_id(&self, id: &SecretId, node: &str) -> Result<SecretId> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO subject_secret (slot, key_id, created_by, created_at)
             VALUES ('current', ?, ?, ?) ON CONFLICT(slot) DO NOTHING",
        )
        .bind(id.as_str())
        .bind(node)
        .bind(SystemTime::now().unix_secs())
        .execute(&mut *tx)
        .await?;
        let stored: String =
            sqlx::query_scalar("SELECT key_id FROM subject_secret WHERE slot = 'current'")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        SecretId::try_from(stored).map_err(|_| StorageError::unreadable_subject_secret_id())
    }

    async fn replace_secret_id(&self, id: &SecretId, node: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO subject_secret (slot, key_id, created_by, created_at)
             VALUES ('current', ?, ?, ?)
             ON CONFLICT(slot) DO UPDATE SET key_id = excluded.key_id,
                created_by = excluded.created_by, created_at = excluded.created_at",
        )
        .bind(id.as_str())
        .bind(node)
        .bind(SystemTime::now().unix_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
