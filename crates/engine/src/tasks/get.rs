use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::task::TaskKind;

use super::current_thresholds::CurrentThresholds;
use super::result_reader::ResultReader;
use super::{TaskRead, TaskView, Tasks};
use crate::error::EngineError;
use crate::live::Live;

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
        let reader = ResultReader::new(self.store.as_ref());
        if !reader.fill(&mut task).await? {
            return Ok(None);
        }
        // A judge's thresholds are in its pinned policy.
        if view == TaskView::CurrentThresholds && task.kind == TaskKind::Classify {
            CurrentThresholds::new(config).apply(&mut task);
        }
        // A judge's subject is never given back.
        let input = if view == TaskView::Full && task.kind == TaskKind::Classify {
            self.store.task_input(id).await?
        } else {
            None
        };
        Ok(Some(TaskRead { task, input }))
    }
}
