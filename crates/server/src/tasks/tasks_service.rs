//! gRPC `Tasks` service: `Classify` and `ClassifyStream` (one input, one
//! task), `Get`, `Watch`, `List`, `Cancel` and `Delete`.
//!
//! With authentication enabled, a task belongs to the token subject that
//! submitted it: reads, cancels and deletes from any other subject (unless
//! it is in the `admin` scope) answer `NOT_FOUND`, exactly as for an unknown
//! id; `List` lists only the caller's own tasks.

use std::pin::Pin;
use std::time::Duration;

use futures::Stream;
use tonic::service::interceptor::InterceptedService;
use tonic::{Request, Response, Status};

use apollo_engine::EngineError;
use apollo_engine::lifecycle::Engine;
use apollo_engine::tasks::TaskRead;
use apollo_proto::tasks_server::{Tasks, TasksServer};
use apollo_proto::{
    CancelTaskRequest, ClassifyChunk, ClassifyRequest, DeleteTaskRequest, GetTaskRequest,
    ListTasksReply, ListTasksRequest, Task, WatchEvent, WatchTaskRequest, watch_event,
};

use crate::auth::{AuthInterceptor, Caller};
use crate::convert::{self, ListRequest, View, progress_to_proto, task_to_proto};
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

    /// Task `id` in `view`, if `caller` may see it (anyone with
    /// authentication disabled). A task that exists but belongs to someone
    /// else is `NOT_FOUND`, as a missing one.
    pub(super) async fn visible(
        &self, id: &str, caller: Option<&Caller>, view: View,
    ) -> Result<TaskRead, Status> {
        match self
            .engine
            .get(id, view.into())
            .await
            .map_err(EngineError::into_status)?
        {
            Some(read) if caller.is_none_or(|c| c.may_access_task(&read.task)) => Ok(read),
            _ => Err(Status::not_found(format!("task `{id}` not found"))),
        }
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

    async fn get(&self, request: Request<GetTaskRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let req = request.into_inner();
        let view = View::from_proto(req.view).map_err(Status::invalid_argument)?;
        tracing::debug!(task = %req.task_id, "Get");
        let read = self.visible(&req.task_id, caller.as_ref(), view).await?;
        Ok(Response::new(task_to_proto(read.task, view, 0)))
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
        let watch = self.engine.watch(&id);
        let service = self.clone();
        let events = futures::stream::unfold(Some(watch), move |watch| {
            let service = service.clone();
            let id = id.clone();
            async move {
                let mut watch = watch?;
                match watch.next().await {
                    Ok(Some(progress)) if progress.state.is_terminal() => {
                        let event = service
                            .visible(&id, None, view)
                            .await
                            .map(|read| WatchEvent {
                                event: Some(watch_event::Event::Task(task_to_proto(
                                    read.task, view, 0,
                                ))),
                            });
                        Some((event, None))
                    }
                    Ok(Some(progress)) => {
                        let event = WatchEvent {
                            event: Some(watch_event::Event::Progress(progress_to_proto(progress))),
                        };
                        Some((Ok(event), Some(watch)))
                    }
                    Ok(None) => None,
                    Err(e) => Some((Err(e.into_status()), None)),
                }
            }
        });
        Ok(Response::new(Box::pin(events)))
    }

    async fn list(
        &self, request: Request<ListTasksRequest>,
    ) -> Result<Response<ListTasksReply>, Status> {
        // Admins (and an auth-disabled server) see every task; anyone else
        // their own.
        let scope = match request.caller() {
            Some(c) if !c.scopes.admin => Some(Some(c.subject)),
            _ => None,
        };
        let query = ListRequest::try_from(request.get_ref())
            .map_err(Status::invalid_argument)?
            .task_query(scope);
        let page = self
            .engine
            .list_tasks(&query)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(ListTasksReply {
            tasks: page
                .tasks
                .into_iter()
                .map(|task| task_to_proto(task, View::Default, 0))
                .collect(),
            next_page_token: page
                .next
                .as_ref()
                .map(convert::page_token)
                .unwrap_or_default(),
        }))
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
        // The run finishes the task cancelled at its next check.
        self.engine
            .wait_for(&id, CANCEL_WAIT)
            .await
            .map_err(EngineError::into_status)?;
        let read = self.visible(&id, caller.as_ref(), View::Default).await?;
        Ok(Response::new(task_to_proto(read.task, View::Default, 0)))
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
}

/// Wrap the engine handle as a tonic service with the PASETO auth
/// interceptor applied, ready to `add_service` to a `Server`.
pub fn tasks_service(
    engine: Engine, auth: AuthInterceptor,
) -> InterceptedService<TasksServer<TasksService>, AuthInterceptor> {
    TasksServer::with_interceptor(TasksService::new(engine), auth)
}
