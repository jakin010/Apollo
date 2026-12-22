use std::time::Duration;

use async_trait::async_trait;

use apollo_domain::Revocation;

use super::SurrealStorage;
use super::conflict::{jitter_ms, retry_conflicts};
use super::dto::{AuthKeyRow, RevocationRow};
use crate::SharedKey;
use crate::error::Result;
use crate::store::AuthStore;

#[async_trait]
impl AuthStore for SurrealStorage {
    async fn auth_key(&self) -> Result<Option<SharedKey>> {
        let mut resp = self
            .db
            .query("SELECT public_key, created_by FROM ONLY type::record('auth_key', 'current')")
            .await?;
        let row: Option<AuthKeyRow> = resp.take(0)?;
        Ok(row.map(|r| SharedKey {
            public_key: r.public_key,
            node: r.created_by,
        }))
    }

    async fn publish_auth_key(&self, public_key: &str, node: &str) -> Result<SharedKey> {
        // CREATE on the one record id is the set-if-absent.
        let mut tries = 0;
        loop {
            let created = self
                .db
                .query(
                    "CREATE type::record('auth_key', 'current')
                     CONTENT { public_key: $key, created_by: $node, created_at: time::now() }
                     RETURN NONE",
                )
                .bind(("key", public_key.to_string()))
                .bind(("node", node.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check);
            let Err(e) = created else {
                return Ok(SharedKey {
                    public_key: public_key.to_string(),
                    node: Some(node.to_string()),
                });
            };
            // Stored first by another ("already exists", or a failed commit
            // when the two overlapped), or ours went through and its answer
            // was lost: look.
            if let Some(stored) = self.auth_key().await? {
                return Ok(stored);
            }
            tries += 1;
            if tries == 6 {
                return Err(e.into());
            }
            tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
        }
    }

    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<()> {
        retry_conflicts(|| async {
            self.db
                .query(
                    "UPSERT type::record('auth_key', 'current')
                     CONTENT { public_key: $key, created_by: $node, created_at: time::now() }
                     RETURN NONE",
                )
                .bind(("key", public_key.to_string()))
                .bind(("node", node.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }

    async fn add_revocation(&self, revocation: &Revocation) -> Result<()> {
        retry_conflicts(|| async {
            self.db
                .query(
                    "UPSERT type::record('revocation', [$kind, $value])
                     CONTENT { kind: $kind, value: $value, revoked_at: time::now() }
                     RETURN NONE",
                )
                .bind(("kind", revocation.kind().to_string()))
                .bind(("value", revocation.value().to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
        })
        .await?;
        Ok(())
    }

    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool> {
        let mut resp = self
            .db
            .query("DELETE type::record('revocation', [$kind, $value]) RETURN BEFORE")
            .bind(("kind", revocation.kind().to_string()))
            .bind(("value", revocation.value().to_string()))
            .await?;
        let removed: Vec<RevocationRow> = resp.take(0)?;
        Ok(!removed.is_empty())
    }

    async fn revocations(&self) -> Result<Vec<Revocation>> {
        // A row of the wrong shape (written by hand) is left out, not a
        // failure of every read.
        let mut resp = self
            .db
            .query(
                "SELECT kind, value FROM revocation
                 WHERE type::is_string(kind) AND type::is_string(value)",
            )
            .await?;
        let rows: Vec<RevocationRow> = resp.take(0)?;
        Ok(rows
            .into_iter()
            .filter_map(|r| Revocation::from_parts(&r.kind, &r.value))
            .collect())
    }
}
