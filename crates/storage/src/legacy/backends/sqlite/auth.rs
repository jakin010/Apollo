use std::time::SystemTime;

use apollo_domain::{Revocation, SystemTimeExt};

use super::SqliteStorage;
use crate::SharedKey;
use crate::error::Result;

impl SqliteStorage {
    pub(super) async fn sqlite_auth_key(&self) -> Result<Option<SharedKey>> {
        let row: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT public_key, created_by FROM auth_key WHERE slot = 'current'")
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(public_key, node)| SharedKey { public_key, node }))
    }

    pub(super) async fn sqlite_publish_auth_key(
        &self, public_key: &str, node: &str,
    ) -> Result<SharedKey> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO auth_key (slot, public_key, created_by, created_at)
             VALUES ('current', ?, ?, ?) ON CONFLICT(slot) DO NOTHING",
        )
        .bind(public_key)
        .bind(node)
        .bind(SystemTime::now().unix_secs())
        .execute(&mut *tx)
        .await?;
        let (public_key, node): (String, Option<String>) =
            sqlx::query_as("SELECT public_key, created_by FROM auth_key WHERE slot = 'current'")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(SharedKey { public_key, node })
    }

    pub(super) async fn sqlite_replace_auth_key(&self, public_key: &str, node: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO auth_key (slot, public_key, created_by, created_at)
             VALUES ('current', ?, ?, ?)
             ON CONFLICT(slot) DO UPDATE SET public_key = excluded.public_key,
                created_by = excluded.created_by, created_at = excluded.created_at",
        )
        .bind(public_key)
        .bind(node)
        .bind(SystemTime::now().unix_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(super) async fn sqlite_add_revocation(&self, revocation: &Revocation) -> Result<()> {
        sqlx::query(
            "INSERT INTO revocations (kind, value, revoked_at) VALUES (?, ?, ?)
             ON CONFLICT(kind, value) DO UPDATE SET revoked_at = excluded.revoked_at",
        )
        .bind(revocation.kind())
        .bind(revocation.value())
        .bind(SystemTime::now().unix_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(super) async fn sqlite_remove_revocation(&self, revocation: &Revocation) -> Result<bool> {
        let res = sqlx::query("DELETE FROM revocations WHERE kind = ? AND value = ?")
            .bind(revocation.kind())
            .bind(revocation.value())
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_revocations(&self) -> Result<Vec<Revocation>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT kind, value FROM revocations ORDER BY kind, value")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(kind, value)| Revocation::from_parts(&kind, &value))
            .collect())
    }
}
