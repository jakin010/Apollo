use std::collections::BTreeMap;

use futures::{StreamExt, TryStreamExt};

use apollo_storage::dto::{TaskPage, TaskQuery};

use super::Tasks;
use super::result_reader::{ResultReader, Revisions};
use crate::error::EngineError;
use crate::ext::TaskExt;
use crate::live::Live;

/// Tasks of a page whose results are read at once.
const RESULT_READS: usize = 8;

impl Tasks {
    /// A page of the tasks `query` matches, newest first, each with its
    /// results as [`TaskView::Default`](super::TaskView::Default) reads them;
    /// `next` continues after its last task. A task purged while the page is
    /// read can be missing from it. Waited for within
    /// `[database].timeout`.
    pub(crate) async fn list(
        &self, live: &Live, query: TaskQuery,
    ) -> Result<TaskPage, EngineError> {
        let tasks = self.clone();
        Self::spawned(&live.config, async move { tasks.list_now(&query).await }).await
    }

    async fn list_now(&self, query: &TaskQuery) -> Result<TaskPage, EngineError> {
        let TaskPage { tasks, next } = self.store.list_tasks(query).await?;
        let reader = ResultReader::new(self.store.as_ref());
        let read: Vec<_> = futures::stream::iter(tasks)
            .map(async |task| {
                let stored = reader.stored(&task).await?;
                Ok::<_, EngineError>((task, stored))
            })
            .buffered(RESULT_READS)
            .try_collect()
            .await?;
        let judged: Vec<String> = read
            .iter()
            .filter(|(task, _)| task.has_judgement())
            .map(|(task, _)| task.id.clone())
            .collect();
        let mut judgements = if judged.is_empty() {
            BTreeMap::new()
        } else {
            self.store.judgements(&judged).await?
        };
        let mut revisions = Revisions::new();
        let mut tasks = Vec::with_capacity(read.len());
        for (mut task, stored) in read {
            let judgement = judgements.remove(&task.id);
            if reader
                .place(&mut task, stored, judgement, &mut revisions)
                .await?
            {
                tasks.push(task);
            }
        }
        Ok(TaskPage { tasks, next })
    }
}
