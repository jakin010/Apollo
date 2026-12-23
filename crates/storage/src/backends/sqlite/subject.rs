use std::time::SystemTime;

use async_trait::async_trait;

use apollo_domain::SystemTimeExt;
use apollo_domain::privacy::{KeyedHash, SecretId};
use apollo_domain::subject::JudgeName;

use super::SqliteStorage;
use super::task::SET_TOMBSTONE;
use crate::dto::OwnerScope;
use crate::error::Result;
use crate::ext::StoredIntExt;
use crate::store::SubjectStore;

/// The condition of a subject's tasks; binds the hash, the judge twice and the
/// owner twice.
const OF_SUBJECT: &str = "subject_key_hash = ? AND kind = 'judge'
    AND (? IS NULL OR judge = ?) AND (? IS NULL OR owner = ?)";

#[async_trait]
impl SubjectStore for SqliteStorage {
    async fn fence_subject(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>> {
        let judge = judge.map(JudgeName::as_str);
        let sql = format!(
            "UPDATE tasks SET {SET_TOMBSTONE}
             WHERE {OF_SUBJECT} AND state != 'deleted' RETURNING id"
        );
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(SystemTime::now().unix_secs())
            .bind(hash.as_str())
            .bind(judge)
            .bind(judge)
            .bind(scope.owner())
            .bind(scope.owner())
            .fetch_all(&self.pool)
            .await?)
    }

    async fn subject_tasks(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>> {
        let judge = judge.map(JudgeName::as_str);
        let sql = format!(
            "SELECT id FROM tasks WHERE {OF_SUBJECT} AND (state != 'deleted'
                OR EXISTS (SELECT 1 FROM task_inputs WHERE task_id = tasks.id)
                OR EXISTS (SELECT 1 FROM results WHERE task_id = tasks.id)
                OR EXISTS (SELECT 1 FROM samples WHERE task_id = tasks.id)
                OR EXISTS (SELECT 1 FROM outbox WHERE task_id = tasks.id)
                OR EXISTS (SELECT 1 FROM judgements WHERE task_id = tasks.id)
                OR EXISTS (SELECT 1 FROM task_refs WHERE task_id = tasks.id))"
        );
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(hash.as_str())
            .bind(judge)
            .bind(judge)
            .bind(scope.owner())
            .bind(scope.owner())
            .fetch_all(&self.pool)
            .await?)
    }

    async fn tasks_under_other_secrets(
        &self, secret_id: &SecretId, scope: &OwnerScope,
    ) -> Result<u64> {
        // Two ranges, which the index on `secret_id` serves; `!=` reads every
        // task.
        let tasks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tasks
             WHERE (secret_id < ? OR secret_id > ?) AND kind = 'judge' AND state != 'deleted'
                AND (? IS NULL OR owner = ?)",
        )
        .bind(secret_id.as_str())
        .bind(secret_id.as_str())
        .bind(scope.owner())
        .bind(scope.owner())
        .fetch_one(&self.pool)
        .await?;
        tasks.stored()
    }
}
