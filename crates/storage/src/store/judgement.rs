use std::collections::BTreeMap;

use apollo_domain::judgement::Judgement;
use async_trait::async_trait;

use crate::error::Result;

/// What Judge tasks concluded.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait JudgementStore: Send + Sync {
    /// The judgement [`TaskStore::finish_task`](super::TaskStore::finish_task)
    /// stored for the task; `None` when there is none.
    async fn judgement(&self, task_id: &str) -> Result<Option<Judgement>>;

    /// The judgements of `task_ids`, by task id; a task without one is absent.
    async fn judgements(&self, task_ids: &[String]) -> Result<BTreeMap<String, Judgement>>;
}
