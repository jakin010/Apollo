use apollo_domain::Input;
use apollo_domain::plan::Plan;
use apollo_domain::slot::Slot;
use apollo_domain::task::Task;
use apollo_domain::value::Sample;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::{Fence, StorageError, TaskSpec};
use async_trait::async_trait;

use super::run_store::{RunStore, Written};
use crate::error::EngineError;

/// The [`RunStore`] of a run beside the database: its task there, each write
/// under the run's fence.
pub(super) struct ClaimedTask<'a> {
    store: &'a dyn Storage,
    task_id: &'a str,
    revision: &'a str,
    fence: Fence<'a>,
}

impl<'a> ClaimedTask<'a> {
    pub(super) fn new(store: &'a dyn Storage, task: &'a Task, fence: Fence<'a>) -> Self {
        Self {
            store,
            task_id: &task.id,
            revision: &task.revision,
            fence,
        }
    }
}

#[async_trait]
impl RunStore for ClaimedTask<'_> {
    fn label(&self) -> &str {
        self.task_id
    }

    async fn input(&self) -> Result<Input, EngineError> {
        let stored = self.store.task_input(self.task_id).await?;
        match stored.map(|stored| stored.input) {
            Some(TaskSpec::Input(input)) => Ok(input),
            Some(TaskSpec::Subject(_)) | None => Err(EngineError::Precondition(format!(
                "task `{}` has no stored input",
                self.task_id
            ))),
        }
    }

    async fn plan(&self) -> Result<Plan, EngineError> {
        let revision = self.revision;
        let bytes = self.store.revision(revision).await?.ok_or_else(|| {
            EngineError::Precondition(format!(
                "task `{}` runs the plan revision `{revision}`, which is not stored",
                self.task_id
            ))
        })?;
        serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Storage(StorageError::Corrupt(format!(
                "the plan revision `{revision}`: {e}"
            )))
        })
    }

    async fn results(&self) -> Result<Vec<(Slot, Update)>, EngineError> {
        Ok(self.store.results(self.task_id).await?)
    }

    async fn write(&self, updates: &[(Slot, Update)]) -> Result<Written, EngineError> {
        let write = self.store.write_batch(self.task_id, self.fence, updates);
        Ok(Written::from_fenced(write.await?))
    }

    async fn samples(&self, slot: &Slot) -> Result<Vec<(Sample, Option<String>)>, EngineError> {
        Ok(self.store.load_samples(self.task_id, slot).await?)
    }

    async fn append_samples(
        &self, slot: &Slot, mr1: &str, samples: &[Sample],
    ) -> Result<Written, EngineError> {
        let write = self
            .store
            .append_samples(self.task_id, slot, mr1, samples, self.fence);
        Ok(Written::from_fenced(write.await?))
    }
}
