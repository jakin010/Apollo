//! gRPC `Tasks` service: `Classify` and `ClassifyStream` (one input, one
//! task), `Judge` (one subject, one task), `Get`, `Watch`, `List`, `Cancel`,
//! `Delete` and `DeleteSubject` (the judge tasks about one subject).
//!
//! With authentication enabled, a task belongs to the token subject that
//! submitted it: reads, cancels and deletes from any other subject (unless
//! it is in the `admin` scope) answer `NOT_FOUND`, exactly as for an unknown
//! id, and so does a source of another subject on `Judge`; `List` lists and
//! `DeleteSubject` deletes only the caller's own tasks.

use std::pin::Pin;
use std::time::Duration;

use futures::Stream;
use tonic::service::interceptor::InterceptedService;
use tonic::{Request, Response, Status};

use apollo_engine::EngineError;
use apollo_engine::lifecycle::Engine;
use apollo_proto::tasks_server::{Tasks, TasksServer};
use apollo_proto::{
    CancelTaskRequest, ClassifyChunk, ClassifyRequest, DeleteSubjectReply, DeleteSubjectRequest,
    DeleteTaskRequest, GetTaskRequest, JudgeRequest, ListTasksReply, ListTasksRequest, Task,
    WatchEvent, WatchTaskRequest,
};

use crate::auth::AuthInterceptor;
use crate::convert::{self, ListRequest, View, deleted_subject_to_proto, task_to_proto};
use crate::ext::{EngineErrorExt, RequestExt};

/// How long `Cancel` waits for the task to finish before answering with it
/// as it is then.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// The `Tasks` service, on the new engine handle.
#[derive(Clone)]
pub struct TasksService {
    pub(super) engine: Engine,
}

type WatchStream = Pin<Box<dyn Stream<Item = Result<WatchEvent, Status>> + Send + 'static>>;

impl TasksService {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

#[tonic::async_trait]
impl Tasks for TasksService {
    async fn classify(&self, request: Request<ClassifyRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let task = self.classify_request(caller, request.into_inner()).await?;
        tracing::info!(task = %task.id, "accepted Classify");
        Ok(Response::new(task))
    }

    async fn classify_stream(
        &self, request: Request<tonic::Streaming<ClassifyChunk>>,
    ) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let task = self.classify_chunks(caller, request.into_inner()).await?;
        tracing::info!(task = %task.id, "accepted ClassifyStream");
        Ok(Response::new(task))
    }

    async fn judge(&self, request: Request<JudgeRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let scope = request.owner_scope();
        let task = self
            .judge_request(caller, &scope, request.into_inner())
            .await?;
        tracing::info!(task = %task.id, "accepted Judge");
        Ok(Response::new(task))
    }

    async fn get(&self, request: Request<GetTaskRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let req = request.into_inner();
        let view = View::from_proto(req.view).map_err(Status::invalid_argument)?;
        tracing::debug!(task = %req.task_id, "Get");
        let read = self.visible(&req.task_id, caller.as_ref(), view).await?;
        Ok(Response::new(self.reply(read.task, view).await))
    }

    type WatchStream = WatchStream;

    async fn watch(
        &self, request: Request<WatchTaskRequest>,
    ) -> Result<Response<WatchStream>, Status> {
        let caller = request.caller();
        let req = request.into_inner();
        let view = View::from_proto(req.view).map_err(Status::invalid_argument)?;
        let id = req.task_id;
        tracing::debug!(task = %id, "Watch");
        // Authorize first; the watch reads the task again.
        self.visible(&id, caller.as_ref(), View::Default).await?;
        let events = self.watch_events(id, view);
        Ok(Response::new(Box::pin(events)))
    }

    async fn list(
        &self, request: Request<ListTasksRequest>,
    ) -> Result<Response<ListTasksReply>, Status> {
        let query = ListRequest::try_from(request.get_ref())
            .map_err(Status::invalid_argument)?
            .task_query(request.listed_owner());
        Ok(Response::new(self.list_page(&query).await?))
    }

    async fn cancel(&self, request: Request<CancelTaskRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let id = request.into_inner().task_id;
        tracing::info!(task = %id, "Cancel");
        // Authorize before acting: a caller may only cancel tasks it can see.
        self.visible(&id, caller.as_ref(), View::Default).await?;
        self.engine
            .cancel(&id)
            .await
            .map_err(EngineError::into_status)?;
        // A waiting task has ended. A run ends its task at its next check.
        self.engine
            .wait_for(&id, CANCEL_WAIT)
            .await
            .map_err(EngineError::into_status)?;
        let read = self.visible(&id, caller.as_ref(), View::Default).await?;
        Ok(Response::new(self.reply(read.task, View::Default).await))
    }

    async fn delete(&self, request: Request<DeleteTaskRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let id = request.into_inner().task_id;
        tracing::info!(task = %id, "Delete");
        // Authorize before acting: a caller may only delete tasks it can see.
        self.visible(&id, caller.as_ref(), View::Default).await?;
        let tombstone = self
            .engine
            .delete_task(&id)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(task_to_proto(tombstone, View::Default, 0)))
    }

    async fn delete_subject(
        &self, request: Request<DeleteSubjectRequest>,
    ) -> Result<Response<DeleteSubjectReply>, Status> {
        let scope = request.owner_scope();
        let convert::DeleteSubjectRequest {
            subject_key,
            judge,
            keep_sources,
        } = request
            .into_inner()
            .try_into()
            .map_err(Status::invalid_argument)?;
        let deleted = self
            .engine
            .delete_subject(&subject_key, judge, keep_sources, &scope)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(deleted_subject_to_proto(deleted)))
    }
}

/// Wrap the engine handle as a tonic service with the PASETO auth
/// interceptor applied, ready to `add_service` to a `Server`.
pub fn tasks_service(
    engine: Engine, auth: AuthInterceptor,
) -> InterceptedService<TasksServer<TasksService>, AuthInterceptor> {
    TasksServer::with_interceptor(TasksService::new(engine), auth)
}
