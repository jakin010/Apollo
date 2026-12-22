use std::future::Future;

use apollo_engine::EngineError;
use apollo_engine::lifecycle::Engine;
use apollo_engine::tasks::{TaskRead, TaskView};
use tonic::Status;

use super::EngineErrorExt;
use crate::auth::Caller;

pub(crate) trait EngineExt {
    /// Task `id` in `view`, if `caller` may see it (anyone with
    /// authentication disabled). A task that exists but belongs to someone
    /// else yields the same `NOT_FOUND` as a missing one.
    fn visible(
        &self, id: &str, caller: Option<&Caller>, view: TaskView,
    ) -> impl Future<Output = Result<TaskRead, Status>> + Send;
}

impl EngineExt for Engine {
    async fn visible(
        &self, id: &str, caller: Option<&Caller>, view: TaskView,
    ) -> Result<TaskRead, Status> {
        match self.get(id, view).await.map_err(EngineError::into_status)? {
            Some(read) if caller.is_none_or(|c| c.may_access(&read.task)) => Ok(read),
            _ => Err(Status::not_found(format!("task `{id}` not found"))),
        }
    }
}
