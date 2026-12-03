use std::future::Future;

use apollo_domain::Task;
use apollo_engine::{Engine, EngineError};
use tonic::Status;

use super::EngineErrorExt;
use crate::auth::Caller;

pub(crate) trait EngineExt {
    /// Load task `id` if `caller` may see it (always without authentication).
    /// A task that exists but belongs to someone else yields the same
    /// `NOT_FOUND` as a missing one.
    fn visible_task(
        &self, id: &str, caller: Option<&Caller>,
    ) -> impl Future<Output = Result<Task, Status>> + Send;
}

impl EngineExt for Engine {
    async fn visible_task(&self, id: &str, caller: Option<&Caller>) -> Result<Task, Status> {
        match self.get_task(id).await.map_err(EngineError::into_status)? {
            Some(task) if caller.is_none_or(|c| c.may_access(&task)) => Ok(task),
            _ => Err(Status::not_found(format!("task '{id}' not found"))),
        }
    }
}
