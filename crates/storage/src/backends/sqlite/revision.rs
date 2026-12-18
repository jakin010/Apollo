use async_trait::async_trait;

use super::SqliteStorage;
use crate::error::Result;
use crate::store::RevisionStore;

#[async_trait]
impl RevisionStore for SqliteStorage {
    async fn put_revision(&self, hash: &str, plan: &[u8]) -> Result<()> {
        sqlx::query(
            "INSERT INTO revisions (hash, plan, created_at) VALUES (?, ?, unixepoch())
             ON CONFLICT(hash) DO NOTHING",
        )
        .bind(hash)
        .bind(plan)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn revision(&self, hash: &str) -> Result<Option<Vec<u8>>> {
        let plan = sqlx::query_scalar("SELECT plan FROM revisions WHERE hash = ?")
            .bind(hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(plan)
    }
}
