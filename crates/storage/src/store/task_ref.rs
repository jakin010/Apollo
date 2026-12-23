use std::collections::BTreeMap;

use apollo_domain::model::ModelName;
use async_trait::async_trait;

use crate::dto::{OwnerScope, SourceHead, SourceStep, TaskRef};
use crate::error::Result;

/// The sources of Judge tasks: the Classify tasks their subjects refer to.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait TaskRefStore: Send + Sync {
    /// The refs [`TaskStore::create_task`](super::TaskStore::create_task)
    /// stored with the task, in part order; empty when there are none.
    async fn task_refs(&self, task_id: &str) -> Result<Vec<TaskRef>>;

    /// The ids of the sources the task's refs name, once each and in no order:
    /// those still stored, as tombstones too, and in `scope`. Reads no stored
    /// content, so one that can't be read never stops a delete.
    async fn source_ids(&self, task_id: &str, scope: &OwnerScope) -> Result<Vec<String>>;

    /// What is stored of each task in `ids`, once and in no order, whatever
    /// its owner, kind or state; an unknown id is absent.
    async fn source_heads(&self, ids: &[String]) -> Result<Vec<SourceHead>>;

    /// Every stored step of each task in `ids`, in slot order, by task id; a
    /// task without any is absent. Only the steps of `models` carry their
    /// output and samples. A task's steps are read at one moment, so none
    /// misses samples that a delete is removing.
    async fn source_results(
        &self, ids: &[String], models: &[ModelName],
    ) -> Result<BTreeMap<String, Vec<SourceStep>>>;
}
