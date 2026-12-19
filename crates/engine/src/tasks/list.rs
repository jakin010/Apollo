use futures::{StreamExt, TryStreamExt};

use apollo_storage::dto::{TaskPage, TaskQuery};

use super::Tasks;
use super::result_reader::{Plans, ResultReader};
use super::stored_results::StoredResults;
use crate::error::EngineError;
use crate::live::Live;

/// Tasks of a page whose results are read at once.
const RESULT_READS: usize = 8;

impl Tasks {
    /// A page of the tasks `query` matches, newest first, each with its
    /// results as [`TaskView::Default`](super::TaskView::Default) reads them;
    /// `next` continues after its last task. Waited for within
    /// `[database].timeout`.
    pub(crate) async fn list(
        &self, live: &Live, query: TaskQuery,
    ) -> Result<TaskPage, EngineError> {
        let tasks = self.clone();
        Self::spawned(&live.config, async move { tasks.list_now(&query).await }).await
    }

    async fn list_now(&self, query: &TaskQuery) -> Result<TaskPage, EngineError> {
        let TaskPage { tasks, next } = self.store.list_tasks(query).await?;
        let read: Vec<_> = futures::stream::iter(tasks)
            .map(async |task| {
                let stored = self.store.results(&task.id).await?;
                Ok::<_, EngineError>((task, StoredResults::new(stored)))
            })
            .buffered(RESULT_READS)
            .try_collect()
            .await?;
        let reader = ResultReader::new(self.store.as_ref());
        let mut plans = Plans::new();
        let mut tasks = Vec::with_capacity(read.len());
        for (mut task, stored) in read {
            reader.place(&mut task, stored, &mut plans).await?;
            tasks.push(task);
        }
        Ok(TaskPage { tasks, next })
    }
}
