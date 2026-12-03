//! gRPC `Inference` service: `Classify` / `ClassifyStream` (one input -> one
//! task), `GetTask`, `WatchTask`, `ListTasks`, `CancelTask`, `DeleteTask` and
//! `ListModels`.
//!
//! With authentication enabled, a task belongs to the token subject that
//! submitted it: reads and cancels from any other subject (unless it is an
//! admin) answer `NOT_FOUND`, exactly as for an unknown id, so task ids reveal
//! nothing to other callers; `ListTasks` lists only the caller's own tasks.
//! Deletes are scoped the same way.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use futures::{Stream, TryStreamExt};
use tokio::io::AsyncWriteExt;
use tonic::service::interceptor::InterceptedService;
use tonic::{Request, Response, Status};

use apollo_domain::Input;
use apollo_engine::{Engine, EngineError, Run, Submission, Submitted};
use apollo_proto::classify_chunk::Payload;
use apollo_proto::inference_server::{Inference, InferenceServer};
use apollo_proto::{
    CancelTaskRequest, ClassifyChunk, ClassifyRequest, DeleteTaskRequest, GetTaskRequest,
    ListModelsRequest, ListModelsResponse, ListTasksRequest, ListTasksResponse, Task,
    WatchTaskRequest,
};

use super::staged_upload::StagedUpload;
use crate::auth::{AuthInterceptor, Caller};
use crate::convert::{self, Source, View, task_to_proto};
use crate::ext::{EngineErrorExt, RequestExt, StatusExt};

/// The `Inference` service implementation, wrapping the engine.
#[derive(Clone)]
pub struct InferenceService {
    engine: Engine,
}

type TaskStream = Pin<Box<dyn Stream<Item = Result<Task, Status>> + Send + 'static>>;

/// Everything a submission carries besides its content.
pub(super) struct Accept {
    owner: Option<String>,
    run: Run,
    metadata: BTreeMap<String, String>,
    request_id: Option<String>,
    wait_seconds: u32,
    view: View,
    /// The content's expected BLAKE3 (lowercase hex): a repeat of
    /// `request_id` whose task holds other content is refused.
    expected_blake3: Option<String>,
}

impl Accept {
    pub(super) fn new(
        owner: Option<String>, run: Run, metadata: BTreeMap<String, String>, request_id: String,
        wait_seconds: u32, view: i32,
    ) -> Result<Self, Status> {
        let invalid = Status::invalid_argument;
        convert::check_metadata(&metadata).map_err(invalid)?;
        Ok(Self {
            owner,
            run,
            metadata,
            request_id: convert::request_id(request_id).map_err(invalid)?,
            wait_seconds: convert::wait_seconds(wait_seconds).map_err(invalid)?,
            view: convert::view_from_proto(view).map_err(invalid)?,
            expected_blake3: None,
        })
    }

    /// Take the request's `expected_blake3` (malformed: `INVALID_ARGUMENT`),
    /// kept for the repeat check, and return its `expected_size` (`None`
    /// for 0).
    fn expecting(&mut self, blake3: &str, size: u64) -> Result<Option<u64>, Status> {
        self.expected_blake3 =
            convert::expected_blake3(blake3).map_err(Status::invalid_argument)?;
        Ok((size != 0).then_some(size))
    }
}

/// The content as received, against what the request said to expect:
/// `INVALID_ARGUMENT` naming what differs.
fn check_content(
    expected_size: Option<u64>, expected_blake3: Option<&str>, size: u64, blake3: &str,
) -> Result<(), Status> {
    if let Some(expected) = expected_size
        && size != expected
    {
        return Err(Status::invalid_argument(format!(
            "received {size} bytes of content; expected_size is {expected}"
        )));
    }
    if let Some(expected) = expected_blake3
        && blake3 != expected
    {
        return Err(Status::invalid_argument(format!(
            "content does not match expected_blake3 (its BLAKE3 is {blake3})"
        )));
    }
    Ok(())
}

impl InferenceService {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    /// [`visible_task`] on this service's engine.
    async fn visible_task(
        &self, id: &str, caller: Option<&Caller>,
    ) -> Result<apollo_domain::Task, Status> {
        visible_task(&self.engine, id, caller).await
    }

    /// The task an earlier submission with this `request_id` created, if any.
    async fn existing(&self, accept: &Accept) -> Result<Option<Task>, Status> {
        let Some(rid) = &accept.request_id else {
            return Ok(None);
        };
        let Some(id) = self
            .engine
            .find_request_settled(accept.owner.as_deref(), rid)
            .await
            .map_err(EngineError::into_status)?
        else {
            return Ok(None);
        };
        // A deleted task's key is not run again (FAILED_PRECONDITION).
        self.engine
            .refuse_deleted(&id)
            .await
            .map_err(EngineError::into_status)?;
        self.same_content(&id, accept).await?;
        Ok(Some(self.respond(&id, accept).await?))
    }

    /// With an `expected_blake3`, refuse a repeat of `request_id` whose task
    /// `id` is known to hold other content (`FAILED_PRECONDITION`). A task
    /// whose content hash isn't known yet (a URL not fetched yet) passes.
    async fn same_content(&self, id: &str, accept: &Accept) -> Result<(), Status> {
        let Some(expected) = &accept.expected_blake3 else {
            return Ok(());
        };
        let task = self
            .engine
            .get_task(id)
            .await
            .map_err(EngineError::into_status)?;
        let differs = task
            .iter()
            .flat_map(|t| &t.items)
            .filter_map(|item| item.content_hash.as_ref())
            .any(|hash| hash != expected);
        if differs {
            let rid = accept.request_id.as_deref().unwrap_or_default();
            return Err(Status::failed_precondition(format!(
                "request_id '{rid}' was already used for other content"
            )));
        }
        Ok(())
    }

    /// Submit `input` and answer with its task (waiting if asked). `staged` is
    /// the upload file `input` reads, removed here when no task takes it over;
    /// `content_hash` its BLAKE3, computed while it was received.
    pub(super) async fn accept(
        &self, input: Input, staged: Option<StagedUpload>, content_hash: Option<String>,
        accept: Accept,
    ) -> Result<Task, Status> {
        let submission = Submission {
            input,
            run: accept.run.clone(),
            metadata: accept.metadata.clone(),
            request_id: accept.request_id.clone(),
            content_hash,
        };
        // In a task of its own, so the upload's fate is settled with the
        // submission's outcome even when this call is dropped meanwhile (a
        // client reset or a drain cut).
        let engine = self.engine.clone();
        let owner = accept.owner.clone();
        let submitted = tokio::spawn(async move {
            // From here the file may be a stored task's, also when the process
            // stops before the answer is known: it is removed only once no task
            // reads it (at worst it waits for the next start's sweep).
            let staged = staged.map(StagedUpload::keep);
            let result = engine.submit(submission, owner).await;
            let unread = match &result {
                // The new task reads the file and removes it when done; after
                // an error without an answer, it may have been stored.
                Ok(Submitted { existing, .. }) => *existing,
                Err(e) => !(e.is_storage_timeout() || matches!(e, EngineError::Join(_))),
            };
            if unread && let Some(path) = staged {
                StagedUpload::new(path).discard().await;
            }
            result
        });
        let Submitted { id, existing } = submitted
            .await
            .map_err(|e| Status::internal(format!("submitting task: {e}")))?
            .map_err(EngineError::into_status)?;
        if existing {
            // Stored by a concurrent submission of the same key.
            self.same_content(&id, &accept).await?;
        }
        self.respond(&id, &accept).await
    }

    /// Stage `chunks`, the frames after the init frame, to a new owner-only
    /// upload file, checked against what the init frame announced; the upload,
    /// its size in bytes and its BLAKE3 (the task's content hash, taken on the
    /// way so the worker need not read the file for it).
    pub(super) async fn stage_stream(
        &self, chunks: impl Stream<Item = Result<ClassifyChunk, Status>>,
        expected_size: Option<u64>, expected_blake3: Option<&str>,
    ) -> Result<(StagedUpload, u64, String), Status> {
        let mut chunks = std::pin::pin!(chunks);
        let (staged, mut file) = self.create_upload().await?;
        let cap = self.engine.max_upload_bytes();
        let mut hasher = blake3::Hasher::new();
        let mut total: u64 = 0;
        let mut saw_data = false;
        let result = async {
            while let Some(chunk) = chunks.try_next().await? {
                match chunk.payload {
                    Some(Payload::Data(bytes)) => {
                        total += bytes.len() as u64;
                        if let Some(expected) = expected_size
                            && total > expected
                        {
                            return Err(Status::invalid_argument(format!(
                                "received more than expected_size ({expected} bytes) of content"
                            )));
                        }
                        if let Some(max) = cap
                            && total > max
                        {
                            return Err(Status::too_large(format!(
                                "upload exceeds the {max}-byte limit"
                            )));
                        }
                        saw_data = true;
                        hasher.update(&bytes);
                        file.write_all(&bytes)
                            .await
                            .map_err(|e| Status::internal(format!("writing upload: {e}")))?;
                    }
                    Some(Payload::Init(_)) => {
                        return Err(Status::invalid_argument("unexpected second init frame"));
                    }
                    None => {} // empty message — ignore
                }
            }
            file.flush()
                .await
                .map_err(|e| Status::internal(format!("flushing upload: {e}")))?;
            Ok(())
        }
        .await;
        drop(file);

        if let Err(status) = result {
            staged.discard().await;
            return Err(status);
        }
        if !saw_data {
            staged.discard().await;
            return Err(Status::invalid_argument("no content bytes received"));
        }
        let hash = hasher.finalize().to_hex().to_string();
        if let Err(status) = check_content(expected_size, expected_blake3, total, &hash) {
            staged.discard().await;
            return Err(status);
        }
        Ok((staged, total, hash))
    }

    /// Task `id` as the response to a submission: once finished or after
    /// `wait_seconds`, or as it is now.
    async fn respond(&self, id: &str, accept: &Accept) -> Result<Task, Status> {
        let task = if accept.wait_seconds > 0 {
            let wait = Duration::from_secs(accept.wait_seconds.into());
            self.engine.wait_for(id, wait).await
        } else {
            self.engine.get_task(id).await
        }
        .map_err(EngineError::into_status)?
        .ok_or_else(|| Status::internal(format!("task '{id}' disappeared")))?;
        Ok(task_to_proto(task, accept.view))
    }

    /// A new owner-only file in the private upload dir.
    pub(super) async fn create_upload(&self) -> Result<(StagedUpload, tokio::fs::File), Status> {
        let engine = self.engine.clone();
        // One blocking task creates the file and its guard, so a call dropped
        // mid-open still removes what the open creates: the guard is dropped
        // with the unclaimed result.
        let created = tokio::task::spawn_blocking(move || {
            let dir = engine
                .ensure_upload_dir()
                .map_err(|e| Status::internal(format!("creating upload dir: {e}")))?;
            let path = dir.join(format!("{}.bin", uuid::Uuid::new_v4()));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = options
                .open(&path)
                .map_err(|e| Status::internal(format!("creating upload file: {e}")))?;
            Ok::<_, Status>((StagedUpload::new(path), file))
        })
        .await
        .map_err(|e| Status::internal(format!("creating upload file: {e}")))?;
        let (staged, file) = created?;
        Ok((staged, tokio::fs::File::from_std(file)))
    }
}

#[tonic::async_trait]
impl Inference for InferenceService {
    async fn classify(&self, request: Request<ClassifyRequest>) -> Result<Response<Task>, Status> {
        let owner = request.caller().map(|c| c.subject);
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let source = convert::input_from_proto(req.input).map_err(invalid)?;
        let run = convert::classify_run(req.run).map_err(invalid)?;
        let mut accept = Accept::new(
            owner, run, req.metadata, req.request_id, req.wait_seconds, req.view,
        )?;
        let expected_size = accept.expecting(&req.expected_blake3, req.expected_size)?;
        if matches!(source, Source::Input(_))
            && (expected_size.is_some() || accept.expected_blake3.is_some())
        {
            return Err(Status::invalid_argument(
                "`expected_blake3` and `expected_size` only apply to `media.data`",
            ));
        }

        let (input, staged, content_hash) = match source {
            Source::Input(input) => (input, None, None),
            Source::Data { kind, bytes } => {
                let cap = self.engine.max_upload_bytes();
                let size = bytes.len() as u64;
                // The content is all here, so it is held to the request's own
                // expectations before the repeat check (ClassifyStream can't:
                // a repeat never reads its content). An `expected_size` over
                // the cap is refused as ClassifyStream refuses it; when it
                // matches the content, the content's own cap check below does
                // that, after the repeat check.
                if let (Some(max), Some(expected)) = (cap, expected_size)
                    && expected > max
                    && expected != size
                {
                    return Err(Status::too_large(format!(
                        "expected_size {expected} exceeds the {max}-byte upload limit"
                    )));
                }
                let hash = blake3::hash(&bytes).to_hex().to_string();
                check_content(
                    expected_size,
                    accept.expected_blake3.as_deref(),
                    size,
                    &hash,
                )?;
                // A repeat needs no copy of the content, and is answered even
                // when the cap was lowered since.
                if let Some(task) = self.existing(&accept).await? {
                    return Ok(Response::new(task));
                }
                if let Some(max) = cap
                    && size > max
                {
                    return Err(Status::too_large(format!(
                        "content exceeds the {max}-byte limit"
                    )));
                }
                // Refuse a request this instance can't take before writing its
                // bytes to disk (a proxy may resend it elsewhere).
                let probe = Input::Bytes {
                    path: PathBuf::new(),
                    kind,
                };
                self.engine
                    .check_submission(&probe, &accept.run)
                    .map_err(EngineError::into_status)?;
                let (staged, mut file) = self.create_upload().await?;
                let written = async {
                    file.write_all(&bytes).await?;
                    file.flush().await
                }
                .await;
                if let Err(e) = written {
                    drop(file);
                    staged.discard().await;
                    return Err(Status::internal(format!("writing upload: {e}")));
                }
                (
                    Input::Bytes {
                        path: staged.path().to_path_buf(),
                        kind,
                    },
                    Some(staged),
                    Some(hash),
                )
            }
        };
        let task = self.accept(input, staged, content_hash, accept).await?;
        tracing::info!(task = %task.id, "accepted Classify");
        Ok(Response::new(task))
    }

    async fn classify_stream(
        &self, request: Request<tonic::Streaming<ClassifyChunk>>,
    ) -> Result<Response<Task>, Status> {
        let owner = request.caller().map(|c| c.subject);
        let mut stream = request.into_inner();

        // The opening frame must be `init`.
        let first = stream
            .message()
            .await?
            .ok_or_else(|| Status::invalid_argument("empty stream"))?;
        let init = match first.payload {
            Some(Payload::Init(init)) => init,
            _ => {
                return Err(Status::invalid_argument(
                    "first message must be the init frame",
                ));
            }
        };
        let invalid = Status::invalid_argument;
        let kind = convert::media_kind_from_proto(init.kind).map_err(invalid)?;
        let run = convert::stream_run(init.run).map_err(invalid)?;
        let mut accept = Accept::new(
            owner, run, init.metadata, init.request_id, init.wait_seconds, init.view,
        )?;
        let expected_size = accept.expecting(&init.expected_blake3, init.expected_size)?;
        // A repeat returns the earlier task without reading the content.
        if let Some(task) = self.existing(&accept).await? {
            return Ok(Response::new(task));
        }
        let cap = self.engine.max_upload_bytes();
        // Content announced as larger than every instance takes is refused
        // before a byte of it is sent.
        if let (Some(max), Some(size)) = (cap, expected_size)
            && size > max
        {
            return Err(Status::too_large(format!(
                "expected_size {size} exceeds the {max}-byte upload limit"
            )));
        }

        // Validate models / pipeline and capacity before accepting a single byte,
        // so a bad or unservable request cannot make the server stage a large
        // upload first. `submit` re-checks everything below.
        let probe = Input::Bytes {
            path: PathBuf::new(),
            kind,
        };
        self.engine
            .check_submission(&probe, &accept.run)
            .map_err(EngineError::into_status)?;

        let (staged, total, hash) = self
            .stage_stream(stream, expected_size, accept.expected_blake3.as_deref())
            .await?;
        let input = Input::Bytes {
            path: staged.path().to_path_buf(),
            kind,
        };
        let task = self.accept(input, Some(staged), Some(hash), accept).await?;
        tracing::info!(task = %task.id, bytes = total, ?kind, "accepted ClassifyStream");
        Ok(Response::new(task))
    }

    async fn get_task(&self, request: Request<GetTaskRequest>) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let req = request.into_inner();
        let view = convert::view_from_proto(req.view).map_err(Status::invalid_argument)?;
        tracing::debug!(task = %req.task_id, "GetTask");
        let task = self.visible_task(&req.task_id, caller.as_ref()).await?;
        Ok(Response::new(task_to_proto(task, view)))
    }

    type WatchTaskStream = TaskStream;

    async fn watch_task(
        &self, request: Request<WatchTaskRequest>,
    ) -> Result<Response<TaskStream>, Status> {
        let caller = request.caller();
        let req = request.into_inner();
        let view = convert::view_from_proto(req.view).map_err(Status::invalid_argument)?;
        tracing::debug!(task = %req.task_id, "WatchTask");
        // Authorize first; the watch itself re-reads the task.
        self.visible_task(&req.task_id, caller.as_ref()).await?;
        let watch = self.engine.watch(&req.task_id);
        let stream = futures::stream::unfold(Some(watch), move |watch| async move {
            let mut watch = watch?;
            match watch.next().await {
                Ok(Some(task)) => Some((Ok(task_to_proto(task, view)), Some(watch))),
                Ok(None) => None,
                Err(e) => Some((Err(e.into_status()), None)),
            }
        });
        Ok(Response::new(Box::pin(stream)))
    }

    async fn list_tasks(
        &self, request: Request<ListTasksRequest>,
    ) -> Result<Response<ListTasksResponse>, Status> {
        // Admins (and an auth-disabled server) see every task; anyone else
        // their own.
        let scope = match request.caller() {
            Some(c) if !c.admin => Some(Some(c.subject)),
            _ => None,
        };
        let query =
            convert::task_query(&request.into_inner(), scope).map_err(Status::invalid_argument)?;
        let page = self
            .engine
            .list_tasks(&query)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(ListTasksResponse {
            tasks: page
                .tasks
                .into_iter()
                .map(|t| task_to_proto(t, View::Summary))
                .collect(),
            next_page_token: page
                .next
                .as_ref()
                .map(convert::page_token)
                .unwrap_or_default(),
        }))
    }

    async fn cancel_task(
        &self, request: Request<CancelTaskRequest>,
    ) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let id = request.into_inner().task_id;
        tracing::info!(task = %id, "CancelTask");
        // Authorize before acting: a caller may only cancel tasks it can see.
        self.visible_task(&id, caller.as_ref()).await?;
        self.engine
            .cancel(&id)
            .await
            .map_err(EngineError::into_status)?;
        let task = self.visible_task(&id, caller.as_ref()).await?;
        Ok(Response::new(task_to_proto(task, View::Summary)))
    }

    async fn delete_task(
        &self, request: Request<DeleteTaskRequest>,
    ) -> Result<Response<Task>, Status> {
        let caller = request.caller();
        let id = request.into_inner().task_id;
        tracing::info!(task = %id, "DeleteTask");
        // Authorize before acting: a caller may only delete tasks it can see.
        self.visible_task(&id, caller.as_ref()).await?;
        let tombstone = self
            .engine
            .delete_task(&id)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(task_to_proto(tombstone, View::Summary)))
    }

    async fn list_models(
        &self, _request: Request<ListModelsRequest>,
    ) -> Result<Response<ListModelsResponse>, Status> {
        let catalog = self
            .engine
            .catalog()
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::catalog_to_proto(catalog)))
    }
}

/// Load task `id` from `engine` if `caller` may see it. A task that exists
/// but belongs to someone else yields the same `NOT_FOUND` as a missing one.
pub(crate) async fn visible_task(
    engine: &Engine, id: &str, caller: Option<&Caller>,
) -> Result<apollo_domain::Task, Status> {
    match engine
        .get_task(id)
        .await
        .map_err(EngineError::into_status)?
    {
        Some(task) if may_access(caller, &task) => Ok(task),
        _ => Err(Status::not_found(format!("task '{id}' not found"))),
    }
}

/// Whether `caller` may read / cancel / delete `task`: always without authentication;
/// otherwise admins, and the subject that submitted it. Tasks submitted while
/// authentication was disabled have no owner and are admin-only.
pub(crate) fn may_access(caller: Option<&Caller>, task: &apollo_domain::Task) -> bool {
    match caller {
        None => true,
        Some(c) if c.admin => true,
        Some(c) => task.owner.as_deref() == Some(c.subject.as_str()),
    }
}

/// Wrap an [`Engine`] as a tonic service with the PASETO auth interceptor applied,
/// ready to `add_service` to a `Server`.
pub fn inference_service(
    engine: Engine, auth: AuthInterceptor,
) -> InterceptedService<InferenceServer<InferenceService>, AuthInterceptor> {
    InferenceServer::with_interceptor(InferenceService::new(engine), auth)
}
