use std::collections::BTreeMap;

use async_trait::async_trait;

use super::SurrealStorage;
use super::dto::{PassthroughRow, TaskInputRow};
use crate::dto::TaskInput;
use crate::error::Result;
use crate::ext::IndexedResultsExt;
use crate::store::TaskInputStore;

#[async_trait]
impl TaskInputStore for SurrealStorage {
    async fn task_input(&self, task_id: &str) -> Result<Option<TaskInput>> {
        let row: Option<TaskInputRow> = self
            .db
            .query(
                "SELECT spec_json, passthrough_json
                 FROM ONLY type::record('task_inputs', $id)",
            )
            .bind(("id", task_id.to_string()))
            .await?
            .take_row(0)?;
        row.map(|row| {
            TaskInput::from_stored(task_id, &row.spec_json, row.passthrough_json.as_deref())
        })
        .transpose()
    }

    async fn passthrough(&self, task_id: &str) -> Result<Option<BTreeMap<String, String>>> {
        let row: Option<PassthroughRow> = self
            .db
            .query("SELECT passthrough_json FROM ONLY type::record('task_inputs', $id)")
            .bind(("id", task_id.to_string()))
            .await?
            .take(0)?;
        row.map(|row| TaskInput::passthrough_from_stored(task_id, row.passthrough_json.as_deref()))
            .transpose()
    }
}
