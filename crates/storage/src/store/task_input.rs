use std::collections::BTreeMap;

use async_trait::async_trait;

use crate::dto::TaskInput;
use crate::error::Result;

/// A task's input: its spec and passthrough.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait TaskInputStore: Send + Sync {
    /// The input [`TaskStore::create_task`](super::TaskStore::create_task)
    /// stored with the task; `None` when there is none.
    async fn task_input(&self, task_id: &str) -> Result<Option<TaskInput>>;

    /// The client's passthrough alone, without reading the spec: empty when
    /// the task was created without one, `None` when its input is gone.
    async fn passthrough(&self, task_id: &str) -> Result<Option<BTreeMap<String, String>>>;
}
