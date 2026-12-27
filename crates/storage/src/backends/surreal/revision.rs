use async_trait::async_trait;
use surrealdb::types::Bytes;

use super::SurrealStorage;
use super::dto::RevisionRow;
use crate::error::Result;
use crate::ext::IndexedResultsExt;
use crate::store::RevisionStore;

#[async_trait]
impl RevisionStore for SurrealStorage {
    async fn put_revision(&self, hash: &str, plan: &[u8]) -> Result<()> {
        let created = self
            .db
            .query(
                "CREATE type::record('revisions', $hash)
                 CONTENT { hash: $hash, plan: $plan, created_at: time::unix(time::now()) }
                 RETURN NONE",
            )
            .bind(("hash", hash.to_string()))
            .bind(("plan", Bytes::from(plan.to_vec())))
            .await
            .and_then(surrealdb::IndexedResults::check);
        let Err(error) = created else {
            return Ok(());
        };
        // Stored first by another: "already exists", or a write conflict when
        // the two writes overlapped (SurrealKV); or ours went through and its
        // answer was lost. Either way the stored plan is this one.
        if self.revision(hash).await?.is_some() {
            return Ok(());
        }
        Err(error.into())
    }

    async fn revision(&self, hash: &str) -> Result<Option<Vec<u8>>> {
        let row: Option<RevisionRow> = self
            .db
            .query("SELECT hash, plan, created_at FROM ONLY type::record('revisions', $hash)")
            .bind(("hash", hash.to_string()))
            .await?
            .take_row(0)?;
        Ok(row.map(|row| row.plan.to_vec()))
    }
}
