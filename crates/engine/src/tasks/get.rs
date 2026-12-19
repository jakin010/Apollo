use std::collections::HashMap;
use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::plan::Plan;
use apollo_domain::task::Task;
use apollo_storage::StorageError;

use super::current_thresholds::CurrentThresholds;
use super::stored_results::StoredResults;
use super::{TaskRead, TaskView, Tasks};
use crate::error::EngineError;
use crate::live::Live;

/// The plans read so far, by revision, so a page of tasks reads each once.
pub(super) type Plans = HashMap<String, Arc<Plan>>;

impl Tasks {
    /// The task `task_id` in `view`, with its results; `None` when there is
    /// no such task. A tombstone reads with no results. Waited for within
    /// `[database].timeout`.
    pub(crate) async fn get(
        &self, live: &Live, task_id: &str, view: TaskView,
    ) -> Result<Option<TaskRead>, EngineError> {
        let tasks = self.clone();
        let config = Arc::clone(&live.config);
        let id = task_id.to_string();
        Self::spawned(&live.config, async move {
            tasks.get_now(&config, &id, view).await
        })
        .await
    }

    async fn get_now(
        &self, config: &Config, id: &str, view: TaskView,
    ) -> Result<Option<TaskRead>, EngineError> {
        let Some(mut task) = self.store.get_task(id).await? else {
            return Ok(None);
        };
        let stored = StoredResults::new(self.store.results(id).await?);
        self.place(&mut task, stored, &mut Plans::new()).await?;
        if view == TaskView::CurrentThresholds {
            CurrentThresholds::new(config).apply(&mut task);
        }
        let input = match view {
            TaskView::Full => self.store.task_input(id).await?,
            TaskView::Default | TaskView::CurrentThresholds => None,
        };
        Ok(Some(TaskRead { task, input }))
    }

    /// Sets `task`'s results from `stored`, in the order of the plan its
    /// revision names, which is read only when there are results.
    pub(super) async fn place(
        &self, task: &mut Task, stored: StoredResults, plans: &mut Plans,
    ) -> Result<(), EngineError> {
        if stored.is_empty() {
            return Ok(());
        }
        let plan = match plans.get(&task.revision) {
            Some(plan) => Arc::clone(plan),
            None => {
                let plan = Arc::new(self.plan(task).await?);
                plans.insert(task.revision.clone(), Arc::clone(&plan));
                plan
            }
        };
        stored.apply_to(task, &plan);
        Ok(())
    }

    /// The compiled plan stored under `task`'s revision.
    async fn plan(&self, task: &Task) -> Result<Plan, EngineError> {
        let revision = task.revision.as_str();
        let bytes = self.store.revision(revision).await?.ok_or_else(|| {
            EngineError::Precondition(format!(
                "task `{}` runs the plan revision `{revision}`, which is not stored",
                task.id
            ))
        })?;
        serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Storage(StorageError::Corrupt(format!(
                "the plan revision `{revision}`: {e}"
            )))
        })
    }
}
