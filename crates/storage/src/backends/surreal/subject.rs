use async_trait::async_trait;

use apollo_domain::privacy::{KeyedHash, SecretId};
use apollo_domain::subject::JudgeName;

use super::SurrealStorage;
use crate::dto::OwnerScope;
use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;
use crate::store::SubjectStore;

/// The keys of the live tasks of the subject `$hash`.
const LIVE_TASKS: &str = "
    SELECT VALUE key FROM tasks
    WHERE subject_key_hash = $hash AND kind = 'judge' AND state != 'deleted'
        AND ($judge = NONE OR judge = $judge) AND ($owner = NONE OR owner = $owner)
";

/// The keys of the tasks of the subject `$hash` that are live or still have
/// data.
const TASKS_LEFT: &str = "
    SELECT VALUE key FROM tasks
    WHERE subject_key_hash = $hash AND kind = 'judge'
        AND ($judge = NONE OR judge = $judge) AND ($owner = NONE OR owner = $owner)
        AND (state != 'deleted'
            OR type::record('task_inputs', key).id != NONE
            OR type::record('outbox', key).id != NONE
            OR type::record('judgements', key).id != NONE
            OR array::len((SELECT VALUE id FROM results WHERE task_id = $parent.key LIMIT 1)) > 0
            OR array::len((SELECT VALUE id FROM samples WHERE task_id = $parent.key LIMIT 1)) > 0
            OR array::len((SELECT VALUE id FROM task_refs WHERE task_id = $parent.key LIMIT 1)) > 0)
";

/// How many live judge tasks have another secret than `$secret`. One range of
/// the index on `secret_id` on each side of it: `!=` would read every task, and
/// so would a range that takes in the tasks without a secret.
const UNDER_OTHER_SECRETS: &str = "
    RETURN array::len((SELECT VALUE id FROM tasks
            WHERE secret_id > '' AND secret_id < $secret AND kind = 'judge'
                AND state != 'deleted' AND ($owner = NONE OR owner = $owner)))
        + array::len((SELECT VALUE id FROM tasks
            WHERE secret_id > $secret AND kind = 'judge'
                AND state != 'deleted' AND ($owner = NONE OR owner = $owner)))
";

#[async_trait]
impl SubjectStore for SurrealStorage {
    async fn fence_subject(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>> {
        let live: Vec<String> = self
            .db
            .query(LIVE_TASKS)
            .bind(("hash", hash.as_str().to_string()))
            .bind(("judge", judge.map(|name| name.as_str().to_string())))
            .bind(("owner", scope.owner().map(str::to_string)))
            .await?
            .take(0)?;
        let mut fenced = Vec::with_capacity(live.len());
        for id in live {
            // `false` when another call deleted it since.
            if self.entomb(&id).await? {
                fenced.push(id);
            }
        }
        Ok(fenced)
    }

    async fn subject_tasks(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>> {
        Ok(self
            .db
            .query(TASKS_LEFT)
            .bind(("hash", hash.as_str().to_string()))
            .bind(("judge", judge.map(|name| name.as_str().to_string())))
            .bind(("owner", scope.owner().map(str::to_string)))
            .await?
            .take(0)?)
    }

    async fn tasks_under_other_secrets(
        &self, secret_id: &SecretId, scope: &OwnerScope,
    ) -> Result<u64> {
        self.db
            .query(UNDER_OTHER_SECRETS)
            .bind(("secret", secret_id.as_str().to_string()))
            .bind(("owner", scope.owner().map(str::to_string)))
            .await?
            .take::<Option<i64>>(0)?
            .ok_or_else(|| {
                StorageError::Corrupt("the count of tasks under other secrets is missing".into())
            })?
            .stored()
    }
}
