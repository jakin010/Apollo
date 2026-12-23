use std::collections::BTreeMap;

use async_trait::async_trait;

use super::SqliteStorage;
use crate::dto::TaskInput;
use crate::error::Result;
use crate::store::TaskInputStore;

#[async_trait]
impl TaskInputStore for SqliteStorage {
    async fn task_input(&self, task_id: &str) -> Result<Option<TaskInput>> {
        let row: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT spec_json, passthrough_json FROM task_inputs WHERE task_id = ?")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        row.map(|(spec, passthrough)| {
            TaskInput::from_stored(task_id, &spec, passthrough.as_deref())
        })
        .transpose()
    }

    async fn passthrough(&self, task_id: &str) -> Result<Option<BTreeMap<String, String>>> {
        let json: Option<Option<String>> =
            sqlx::query_scalar("SELECT passthrough_json FROM task_inputs WHERE task_id = ?")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        json.map(|json| TaskInput::passthrough_from_stored(task_id, json.as_deref()))
            .transpose()
    }
}
