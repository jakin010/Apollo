use std::future::Future;

use apollo_engine::lifecycle::Engine;
use apollo_engine::tasks::TaskView;
use apollo_engine::{Engine as LegacyEngine, EngineError};
use tonic::Status;

use super::EngineErrorExt;
use crate::auth::Caller;

pub(crate) trait EngineExt {
    /// The task this engine stores.
    type Task;

    /// Load task `id` if `caller` may see it (always without authentication).
    /// A task that exists but belongs to someone else yields the same
    /// `NOT_FOUND` as a missing one.
    fn visible_task(
        &self, id: &str, caller: Option<&Caller>,
    ) -> impl Future<Output = Result<Self::Task, Status>> + Send;
}

impl EngineExt for Engine {
    /// The task with its results, in the `DEFAULT` view.
    type Task = apollo_domain::task::Task;

    async fn visible_task(&self, id: &str, caller: Option<&Caller>) -> Result<Self::Task, Status> {
        match self
            .get(id, TaskView::Default)
            .await
            .map_err(EngineError::into_status)?
        {
            Some(read) if caller.is_none_or(|c| c.may_access_task(&read.task)) => Ok(read.task),
            _ => Err(Status::not_found(format!("task '{id}' not found"))),
        }
    }
}

impl EngineExt for LegacyEngine {
    type Task = apollo_domain::Task;

    async fn visible_task(&self, id: &str, caller: Option<&Caller>) -> Result<Self::Task, Status> {
        match self.get_task(id).await.map_err(EngineError::into_status)? {
            Some(task) if caller.is_none_or(|c| c.may_access(&task)) => Ok(task),
            _ => Err(Status::not_found(format!("task '{id}' not found"))),
        }
    }
}
