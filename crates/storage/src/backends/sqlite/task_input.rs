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
}
