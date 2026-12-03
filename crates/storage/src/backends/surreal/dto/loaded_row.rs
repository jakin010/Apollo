use surrealdb::types::SurrealValue;

use super::{ItemRow, ModelRow, TaskStateRow};

/// What [`LOAD_TASK`](super::super::task::LOAD_TASK) returns.
#[derive(SurrealValue)]
pub(in crate::backends::surreal) struct LoadedRow {
    pub(in crate::backends::surreal) task: Option<TaskStateRow>,
    pub(in crate::backends::surreal) items: Vec<ItemRow>,
    pub(in crate::backends::surreal) results: Vec<ModelRow>,
}
