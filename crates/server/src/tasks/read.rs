//! The reads of `Get`, `Watch`, `List`, `Cancel` and `Delete`: a task only
//! its owner or an `admin`-scope caller sees, a watch's progress, and a page
//! of tasks.

use futures::Stream;
use tonic::Status;

use apollo_engine::tasks::TaskRead;
use apollo_engine::{EngineError, Phase, TaskQuery};
use apollo_proto as pb;
use apollo_proto::{WatchEvent, watch_event};

use super::TasksService;
use crate::auth::Caller;
use crate::convert::{self, View, progress_to_proto, task_to_proto};
use crate::ext::EngineErrorExt;

impl TasksService {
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

    /// The events of a watch of task `id`, which the caller may see: a
    /// `Progress` per change, then the finished task in `view`, read again
    /// with its results. The stream ends there, when the task is gone, or
    /// with `UNAVAILABLE` once the server stops (another instance can take
    /// the watch up), so an open watch never holds a stop.
    pub(super) fn watch_events(
        &self, id: String, view: View,
    ) -> impl Stream<Item = Result<WatchEvent, Status>> + Send + 'static {
        let watch = self.engine.client_watch(&id);
        let service = self.clone();
        futures::stream::unfold(Some(watch), move |watch| {
            let service = service.clone();
            let id = id.clone();
            async move {
                let mut watch = watch?;
                let lifecycle = service.engine.lifecycle().clone();
                let next = tokio::select! {
                    next = watch.next() => next,
                    () = lifecycle.reached(Phase::Stopping) => Err(EngineError::ShuttingDown),
                };
                match next {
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
        })
    }

    /// The page of tasks `query` asks for, each in the `DEFAULT` view.
    pub(super) async fn list_page(&self, query: &TaskQuery) -> Result<pb::ListTasksReply, Status> {
        let page = self
            .engine
            .list_tasks(query)
            .await
            .map_err(EngineError::into_status)?;
        Ok(pb::ListTasksReply {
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
        })
    }
}
