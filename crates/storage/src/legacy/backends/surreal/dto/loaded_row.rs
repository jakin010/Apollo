use surrealdb::types::SurrealValue;

use super::{ItemRow, ModelRow, TaskStateRow};

/// What [`LOAD_TASK`](super::super::task::LOAD_TASK) returns.
#[derive(SurrealValue)]
pub(in crate::legacy::backends::surreal) struct LoadedRow {
    pub(in crate::legacy::backends::surreal) task: Option<TaskStateRow>,
    pub(in crate::legacy::backends::surreal) items: Vec<ItemRow>,
    pub(in crate::legacy::backends::surreal) results: Vec<ModelRow>,
}
