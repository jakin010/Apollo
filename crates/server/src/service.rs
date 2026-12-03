//! gRPC `Inference` service: `Classify` / `ClassifyStream` (one input -> one
//! task), `GetTask`, `WatchTask`, `ListTasks`, `CancelTask`, `DeleteTask` and
//! `ListModels`.
//! The `serve` helpers also expose the `Blocklist` service (see
//! [`crate::blocklist`]), gRPC server reflection and health, optionally over
//! TLS.
//!
//! With authentication enabled, a task belongs to the token subject that
//! submitted it: reads and cancels from any other subject (unless it is an
//! admin) answer `NOT_FOUND`, exactly as for an unknown id, so task ids reveal
//! nothing to other callers; `ListTasks` lists only the caller's own tasks.
//! Deletes are scoped the same way.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use futures::{Stream, TryStreamExt};
use tokio::io::AsyncWriteExt;
use tokio::sync::{oneshot, watch};
use tonic::metadata::MetadataValue;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Certificate, Identity, ServerTlsConfig};
use tonic::{Request, Response, Status, transport::Server};

use apollo_domain::Input;
use apollo_engine::{Engine, EngineError, Run, StorageError, Submission, Submitted};
use apollo_proto::classify_chunk::Payload;
use apollo_proto::inference_server::{Inference, InferenceServer};
use apollo_proto::{
    CancelTaskRequest, ClassifyChunk, ClassifyRequest, DeleteTaskRequest, GetTaskRequest,
    ListModelsRequest, ListModelsResponse, ListTasksRequest, ListTasksResponse, Task,
    WatchTaskRequest,
};

use crate::age::Aging;
use crate::auth::{AuthInterceptor, Caller};
use crate::blocklist::blocklist_service;
use crate::convert::{self, Source, View, task_to_proto};
use crate::health::Health;
use crate::staged_upload::StagedUpload;

/// The `Inference` service implementation, wrapping the engine.
#[derive(Clone)]
pub struct InferenceService {
    engine: Engine,
}

impl InferenceService {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

type TaskStream = Pin<Box<dyn Stream<Item = Result<Task, Status>> + Send + 'static>>;

/// Everything a submission carries besides its content.
struct Accept {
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
    fn new(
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

#[tonic::async_trait]
impl Inference for InferenceService {
    async fn classify(&self, request: Request<ClassifyRequest>) -> Result<Response<Task>, Status> {
        let owner = caller(&request).map(|c| c.subject);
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
                    return Err(too_large(format!(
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
                    return Err(too_large(format!("content exceeds the {max}-byte limit")));
                }
                // Refuse a request this instance can't take before writing its
                // bytes to disk (a proxy may resend it elsewhere).
                let probe = Input::Bytes {
                    path: PathBuf::new(),
                    kind,
                };
                self.engine
                    .check_submission(&probe, &accept.run)
                    .map_err(engine_to_status)?;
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
        let owner = caller(&request).map(|c| c.subject);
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
            return Err(too_large(format!(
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
            .map_err(engine_to_status)?;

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
        let caller = caller(&request);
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
        let caller = caller(&request);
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
                Err(e) => Some((Err(engine_to_status(e)), None)),
            }
        });
        Ok(Response::new(Box::pin(stream)))
    }

    async fn list_tasks(
        &self, request: Request<ListTasksRequest>,
    ) -> Result<Response<ListTasksResponse>, Status> {
        // Admins (and an auth-disabled server) see every task; anyone else
        // their own.
        let scope = match caller(&request) {
            Some(c) if !c.admin => Some(Some(c.subject)),
            _ => None,
        };
        let query =
            convert::task_query(&request.into_inner(), scope).map_err(Status::invalid_argument)?;
        let page = self
            .engine
            .list_tasks(&query)
            .await
            .map_err(engine_to_status)?;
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
        let caller = caller(&request);
        let id = request.into_inner().task_id;
        tracing::info!(task = %id, "CancelTask");
        // Authorize before acting: a caller may only cancel tasks it can see.
        self.visible_task(&id, caller.as_ref()).await?;
        self.engine.cancel(&id).await.map_err(engine_to_status)?;
        let task = self.visible_task(&id, caller.as_ref()).await?;
        Ok(Response::new(task_to_proto(task, View::Summary)))
    }

    async fn delete_task(
        &self, request: Request<DeleteTaskRequest>,
    ) -> Result<Response<Task>, Status> {
        let caller = caller(&request);
        let id = request.into_inner().task_id;
        tracing::info!(task = %id, "DeleteTask");
        // Authorize before acting: a caller may only delete tasks it can see.
        self.visible_task(&id, caller.as_ref()).await?;
        let tombstone = self
            .engine
            .delete_task(&id)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(task_to_proto(tombstone, View::Summary)))
    }

    async fn list_models(
        &self, _request: Request<ListModelsRequest>,
    ) -> Result<Response<ListModelsResponse>, Status> {
        let catalog = self.engine.catalog().await.map_err(engine_to_status)?;
        Ok(Response::new(convert::catalog_to_proto(catalog)))
    }
}

impl InferenceService {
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
            .map_err(engine_to_status)?
        else {
            return Ok(None);
        };
        // A deleted task's key is not run again (FAILED_PRECONDITION).
        self.engine
            .refuse_deleted(&id)
            .await
            .map_err(engine_to_status)?;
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
        let task = self.engine.get_task(id).await.map_err(engine_to_status)?;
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
    async fn accept(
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
            .map_err(engine_to_status)?;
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
    async fn stage_stream(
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
                            return Err(too_large(format!("upload exceeds the {max}-byte limit")));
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
        .map_err(engine_to_status)?
        .ok_or_else(|| Status::internal(format!("task '{id}' disappeared")))?;
        Ok(task_to_proto(task, accept.view))
    }

    /// A new owner-only file in the private upload dir.
    async fn create_upload(&self) -> Result<(StagedUpload, tokio::fs::File), Status> {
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

/// Load task `id` from `engine` if `caller` may see it. A task that exists
/// but belongs to someone else yields the same `NOT_FOUND` as a missing one.
pub(crate) async fn visible_task(
    engine: &Engine, id: &str, caller: Option<&Caller>,
) -> Result<apollo_domain::Task, Status> {
    match engine.get_task(id).await.map_err(engine_to_status)? {
        Some(task) if may_access(caller, &task) => Ok(task),
        _ => Err(Status::not_found(format!("task '{id}' not found"))),
    }
}

/// The authenticated caller, or `None` when authentication is disabled.
pub(crate) fn caller<T>(request: &Request<T>) -> Option<Caller> {
    request.extensions().get::<Caller>().cloned()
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

/// Make `aws-lc-rs` the process-wide rustls crypto provider (unless one is
/// already set). rustls only picks a default automatically when exactly one
/// backend is compiled in; this binary links both `ring` and `aws-lc-rs`, and
/// both tonic's server TLS setup and the SurrealDB client's `wss://` connection
/// rely on the process default, so without this they panic. Every other TLS
/// client (media downloads, webhooks, model downloads) uses the default once one
/// is set, so this picks `aws-lc-rs`, which reqwest falls back to anyway and
/// which accepts everything `ring` does plus P-521 certificates. The binary calls
/// it first thing; [`serve`] calls it again before serving TLS (a no-op once set).
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// PEM material for serving TLS.
#[derive(Clone)]
pub struct TlsSettings {
    /// Certificate chain presented to clients (leaf first).
    pub cert_pem: Vec<u8>,
    /// Private key for `cert_pem`.
    pub key_pem: Vec<u8>,
    /// When set, clients must present a certificate signed by this CA bundle
    /// (mutual TLS).
    pub client_ca_pem: Option<Vec<u8>>,
}

impl TlsSettings {
    fn server_config(&self) -> ServerTlsConfig {
        let mut config =
            ServerTlsConfig::new().identity(Identity::from_pem(&self.cert_pem, &self.key_pem));
        if let Some(ca) = &self.client_ca_pem {
            config = config
                .client_ca_root(Certificate::from_pem(ca))
                .client_auth_optional(false);
        }
        config
    }
}

/// Map engine errors to gRPC status codes. Submit-time validation failures are
/// client errors, and a database that didn't answer in time is unavailable;
/// everything else is internal.
pub(crate) fn engine_to_status(e: EngineError) -> Status {
    match e {
        // Probably unreachable for now, so worth retrying. A Classify told so may
        // still have its task stored and run once the database answers: a retry
        // with the same `request_id` then gets that task instead of another.
        e if e.is_storage_timeout() => Status::unavailable(e.to_string()),
        EngineError::UnknownModel(_) | EngineError::Incompatible(_) | EngineError::Config(_) => {
            Status::invalid_argument(e.to_string())
        }
        EngineError::UnknownTask(_) => Status::not_found(e.to_string()),
        // Blocklists: a list no model here matches against, one not created
        // yet, a write refused before anything was written, and one that kept
        // conflicting with other writers (nothing written; worth retrying).
        EngineError::UnknownList(_) => Status::failed_precondition(e.to_string()),
        EngineError::Storage(StorageError::NoSuchList(_)) => Status::not_found(e.to_string()),
        EngineError::Storage(StorageError::Invalid(_)) => Status::invalid_argument(e.to_string()),
        EngineError::Storage(StorageError::Contended(_)) => Status::unavailable(e.to_string()),
        EngineError::Invalid(_) => Status::invalid_argument(e.to_string()),
        EngineError::Precondition(_) => Status::failed_precondition(e.to_string()),
        // Every instance would refuse it too.
        EngineError::ListFull(message) => too_large(message),
        // A watch ended by the stop: another instance can take it up.
        EngineError::ShuttingDown => Status::unavailable("server stopping; watch again"),
        EngineError::Overloaded { reason, .. } => {
            // Nothing was stored, so the request may be sent to another
            // instance; the tag lets a proxy or client tell this apart from a
            // size limit, which every instance would refuse.
            let mut status = Status::resource_exhausted(e.to_string());
            status.metadata_mut().insert(
                OVERLOADED_HEADER,
                MetadataValue::from_static(reason.as_str()),
            );
            status
        }
        other => Status::internal(other.to_string()),
    }
}

/// Response metadata on an overloaded refusal: `queue`, `memory` or `model`.
const OVERLOADED_HEADER: &str = "apollo-overloaded";

/// A size-limit refusal. Every instance would refuse it too, so it tells gRPC
/// retry policies not to retry (`grpc-retry-pushback-ms: -1`).
fn too_large(message: String) -> Status {
    let mut status = Status::resource_exhausted(message);
    status
        .metadata_mut()
        .insert("grpc-retry-pushback-ms", MetadataValue::from_static("-1"));
    status
}

/// Wrap an [`Engine`] as a tonic service with the PASETO auth interceptor applied,
/// ready to `add_service` to a `Server`.
pub fn inference_service(
    engine: Engine, auth: AuthInterceptor,
) -> InterceptedService<InferenceServer<InferenceService>, AuthInterceptor> {
    InferenceServer::with_interceptor(InferenceService::new(engine), auth)
}

/// Build the gRPC reflection service advertising the `Inference` and
/// `Blocklist` services (and the shared messages) plus the standard health
/// service, so tools like grpcurl can call them without local `.proto` files.
/// Panics only if a compiled-in descriptor is malformed.
fn reflection_service() -> tonic_reflection::server::v1::ServerReflectionServer<
    impl tonic_reflection::server::v1::ServerReflection,
> {
    tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(apollo_proto::INFERENCE_DESCRIPTOR_SET)
        .register_encoded_file_descriptor_set(apollo_proto::BLOCKLIST_DESCRIPTOR_SET)
        .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET)
        .build_v1()
        .expect("embedded gRPC reflection descriptor must be valid")
}

/// Why serving failed.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("binding {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error(transparent)]
    Transport(#[from] tonic::transport::Error),
}

/// Serve the `Inference` and `Blocklist` APIs (plus reflection and health) on
/// `addr` until the engine's lifecycle stops, over TLS when `tls` is given.
pub async fn serve(
    engine: Engine, addr: SocketAddr, auth: AuthInterceptor, tls: Option<TlsSettings>,
) -> Result<(), ServeError> {
    serve_with_shutdown(engine, addr, std::future::pending(), auth, tls).await
}

/// [`serve`] until `shutdown` resolves too, which drains and stops the
/// engine's lifecycle at once (with no drain delay).
pub async fn serve_with_shutdown<F>(
    engine: Engine, addr: SocketAddr, shutdown: F, auth: AuthInterceptor, tls: Option<TlsSettings>,
) -> Result<(), ServeError>
where
    F: Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind { addr, source })?;
    let lc = engine.lifecycle().clone();
    let health = Health::new(&lc).await;
    let serve = serve_on(engine, listener, health, auth, tls);
    tokio::pin!(serve);
    tokio::select! {
        served = &mut serve => return Ok(served?),
        () = shutdown => {}
    }
    lc.drain();
    lc.stopping();
    Ok(serve.await?)
}

/// Serve on a listener the caller has bound already (so a taken port fails
/// the start before anything else happens), with `health` answering gRPC
/// health checks. Once the engine's lifecycle is stopping, the listener
/// closes, so new connections are refused at once, and the open ones are
/// told to finish (GOAWAY); this ends once they have. Dropping it cuts the
/// calls still open (see [`serve_until_stopped`](crate::serve_until_stopped)).
/// With `[app].max_connection_age_secs`, connections are told to finish at
/// that age too.
pub async fn serve_on(
    engine: Engine, listener: tokio::net::TcpListener, health: Health, auth: AuthInterceptor,
    tls: Option<TlsSettings>,
) -> Result<(), tonic::transport::Error> {
    let config = engine.config();
    let aging = Aging::from_secs(
        config.app.max_connection_age_secs,
        config.app.max_connection_age_grace_secs,
    );
    serve_aging(engine, listener, health, auth, tls, aging).await
}

/// [`serve_on`], with connections told to finish at `aging`'s age, if any.
pub(crate) async fn serve_aging(
    engine: Engine, listener: tokio::net::TcpListener, health: Health, auth: AuthInterceptor,
    tls: Option<TlsSettings>, aging: Option<Aging>,
) -> Result<(), tonic::transport::Error> {
    let addr = listener
        .local_addr()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
    let (closed, on_closed) = oneshot::channel();
    // Dropped with this future, which cuts the connections still open.
    let (_server, server) = watch::channel(());
    let incoming = crate::stop::incoming(listener, engine.lifecycle().clone(), closed, server);
    let router = router(engine, addr, &health, auth, tls.as_ref())?;
    let Some(aging) = aging else {
        return router
            .serve_with_incoming_shutdown(incoming, async {
                // Fired once the listener is dropped, so GOAWAY follows it.
                let _ = on_closed.await;
            })
            .await;
    };
    tracing::info!(
        age = ?aging.age,
        grace = ?aging.grace,
        "gRPC connections are told to reconnect at max_connection_age, give or take 10%"
    );
    // The end of `incoming` is the stop.
    crate::age::serve(router, incoming, aging).await;
    Ok(())
}

/// The services, ready to serve on `addr`.
fn router(
    engine: Engine, addr: SocketAddr, health: &Health, auth: AuthInterceptor,
    tls: Option<&TlsSettings>,
) -> Result<tonic::transport::server::Router, tonic::transport::Error> {
    let mut builder = Server::builder();
    if let Some(tls) = tls {
        install_crypto_provider();
        builder = builder.tls_config(tls.server_config())?;
    }
    tracing::info!(
        %addr,
        tls = tls.is_some(),
        mutual_tls = tls.is_some_and(|t| t.client_ca_pem.is_some()),
        "serving Inference and Blocklist gRPC (reflection + health enabled)"
    );
    Ok(builder
        .add_service(blocklist_service(engine.clone(), auth.clone()))
        .add_service(inference_service(engine, auth))
        .add_service(reflection_service())
        .add_service(health.service()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;

    use apollo_config::{Config, DatabaseConfig, SqliteConfig};
    use apollo_domain::{ErrorKind, Item, TaskState, Url};
    use apollo_storage::{Storage, StorageError};
    use tokio::sync::oneshot;
    use tonic_health::pb::health_check_response::ServingStatus as Wire;

    #[test]
    fn a_storage_timeout_is_unavailable_and_other_storage_errors_internal() {
        let timeout = EngineError::Storage(StorageError::Timeout(Duration::from_secs(30)));
        assert_eq!(engine_to_status(timeout).code(), tonic::Code::Unavailable);
        let other = EngineError::Storage(StorageError::Surreal("boom".into()));
        assert_eq!(engine_to_status(other).code(), tonic::Code::Internal);
    }

    #[test]
    fn blocklist_errors_map_to_their_codes() {
        use tonic::Code;
        for (error, code) in [
            (
                EngineError::UnknownList("l".into()),
                Code::FailedPrecondition,
            ),
            (
                EngineError::Storage(StorageError::NoSuchList("l".into())),
                Code::NotFound,
            ),
            (
                EngineError::Storage(StorageError::Invalid("adds[0]".into())),
                Code::InvalidArgument,
            ),
            (
                EngineError::Storage(StorageError::Contended("conflict".into())),
                Code::Unavailable,
            ),
            (
                EngineError::Config("category 9".into()),
                Code::InvalidArgument,
            ),
            (
                EngineError::Invalid("hashes[1]".into()),
                Code::InvalidArgument,
            ),
            (
                EngineError::Precondition("not completed".into()),
                Code::FailedPrecondition,
            ),
        ] {
            assert_eq!(engine_to_status(error).code(), code);
        }
        // A full list: every instance would refuse it too.
        let full = engine_to_status(EngineError::ListFull("over 2".into()));
        assert_eq!(
            (full.code(), full.message()),
            (Code::ResourceExhausted, "over 2")
        );
        assert_eq!(full.metadata().get("grpc-retry-pushback-ms").unwrap(), "-1");
        assert!(full.metadata().get(OVERLOADED_HEADER).is_none());
    }

    #[test]
    fn shutting_down_maps_to_unavailable() {
        let status = engine_to_status(EngineError::ShuttingDown);
        assert_eq!(status.code(), tonic::Code::Unavailable);
        assert_eq!(status.message(), "server stopping; watch again");
    }

    pub(crate) struct Fixture {
        pub(crate) engine: Engine,
        pub(crate) storage: Arc<dyn Storage>,
        _dir: tempfile::TempDir,
    }

    async fn fixture() -> Fixture {
        fixture_with("").await
    }

    /// A fixture whose config also has the TOML given (models are never loaded).
    pub(crate) async fn fixture_with(toml: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let mut config: Config = apollo_config::load::from_str(toml).unwrap();
        config.validate().unwrap();
        config.database = DatabaseConfig {
            sqlite: Some(SqliteConfig {
                path: dir.path().join("t.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage.clone(), None);
        Fixture {
            engine,
            storage,
            _dir: dir,
        }
    }

    fn stored_task(id: &str, owner: Option<&str>) -> apollo_domain::Task {
        let input = Input::Image(Url {
            main: "https://example.com/a.png".into(),
            fallback: None,
        });
        apollo_domain::Task::new(
            id,
            vec![Item::new(input, vec!["m".into()], None)],
            owner.map(str::to_string),
        )
    }

    fn as_caller<T>(msg: T, subject: Option<&str>, admin: bool) -> Request<T> {
        as_caller_with(msg, subject, admin, false)
    }

    /// `msg` as the authentication interceptor passes it on: from `subject`
    /// (none with authentication disabled), with its admin and blocklist flags.
    pub(crate) fn as_caller_with<T>(
        msg: T, subject: Option<&str>, admin: bool, blocklist_writer: bool,
    ) -> Request<T> {
        let mut req = Request::new(msg);
        if let Some(subject) = subject {
            req.extensions_mut().insert(Caller {
                subject: subject.into(),
                admin,
                blocklist_writer,
            });
        }
        req
    }

    fn get(id: &str) -> GetTaskRequest {
        GetTaskRequest {
            task_id: id.into(),
            view: 0,
        }
    }

    #[tokio::test]
    async fn tasks_are_scoped_to_their_owner() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        f.storage
            .create_task(&stored_task("alice-task", Some("alice")), None, None)
            .await
            .unwrap();
        f.storage
            .create_task(&stored_task("anon-task", None), None, None)
            .await
            .unwrap();

        let ok = |r: Result<Response<Task>, Status>| r.map(|r| r.into_inner().id).unwrap();
        let denied = |r: Result<Response<Task>, Status>| r.unwrap_err();

        // Owner, admin, and an auth-disabled server may read it.
        assert_eq!(
            ok(svc
                .get_task(as_caller(get("alice-task"), Some("alice"), false))
                .await),
            "alice-task"
        );
        assert_eq!(
            ok(svc
                .get_task(as_caller(get("alice-task"), Some("ops"), true))
                .await),
            "alice-task"
        );
        assert_eq!(
            ok(svc
                .get_task(as_caller(get("alice-task"), None, false))
                .await),
            "alice-task"
        );

        // Another subject gets exactly what an unknown id gets.
        let other = denied(
            svc.get_task(as_caller(get("alice-task"), Some("bob"), false))
                .await,
        );
        let missing = denied(
            svc.get_task(as_caller(get("no-such"), Some("bob"), false))
                .await,
        );
        assert_eq!(other.code(), tonic::Code::NotFound);
        assert_eq!(
            other.message().replace("alice-task", "<id>"),
            missing.message().replace("no-such", "<id>")
        );

        // Ownerless tasks (submitted without auth) are admin-only once auth is on.
        assert_eq!(
            denied(
                svc.get_task(as_caller(get("anon-task"), Some("alice"), false))
                    .await
            )
            .code(),
            tonic::Code::NotFound
        );
        assert_eq!(
            ok(svc
                .get_task(as_caller(get("anon-task"), Some("ops"), true))
                .await),
            "anon-task"
        );

        // A non-owner cannot cancel; the owner can.
        let cancel = |id: &str| CancelTaskRequest { task_id: id.into() };
        let err = svc
            .cancel_task(as_caller(cancel("alice-task"), Some("bob"), false))
            .await
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::NotFound);
        let t = f.storage.get_task("alice-task").await.unwrap().unwrap();
        assert_eq!(
            t.state,
            TaskState::Queued,
            "bob's cancel must not take effect"
        );
        svc.cancel_task(as_caller(cancel("alice-task"), Some("alice"), false))
            .await
            .unwrap();
        let t = f.storage.get_task("alice-task").await.unwrap().unwrap();
        assert_eq!(t.state, TaskState::Cancelled);
    }

    fn classify_data(models: &[&str], request_id: &str) -> ClassifyRequest {
        use apollo_proto::{Media, ModelList, classify_request, media};
        ClassifyRequest {
            input: Some(classify_request::Input::Media(Media {
                kind: apollo_proto::MediaKind::Image as i32,
                source: Some(media::Source::Data(vec![1, 2, 3])),
                fallback_url: String::new(),
            })),
            run: Some(classify_request::Run::Models(ModelList {
                names: models.iter().map(ToString::to_string).collect(),
            })),
            request_id: request_id.into(),
            ..Default::default()
        }
    }

    fn data_chunk(bytes: &[u8]) -> Result<ClassifyChunk, Status> {
        Ok(ClassifyChunk {
            payload: Some(Payload::Data(bytes.to_vec())),
        })
    }

    #[tokio::test]
    async fn a_stream_dropped_mid_upload_removes_what_it_staged() {
        use futures::StreamExt;
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        let chunks = futures::stream::iter([data_chunk(b"abc")]).chain(futures::stream::pending());
        let staging =
            tokio::spawn(async move { svc.stage_stream(chunks, None, None).await.map(|_| ()) });
        staged(&f.engine, 1).await;
        // What hyper does with a handler whose client reset the stream.
        staging.abort();
        assert!(staging.await.unwrap_err().is_cancelled());
        staged(&f.engine, 0).await;
    }

    #[tokio::test]
    async fn create_upload_dropped_at_any_point_leaves_no_file() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        for yields in 0..40 {
            let mut create = std::pin::pin!(svc.create_upload());
            for _ in 0..yields {
                if futures::poll!(create.as_mut()).is_ready() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        staged(&f.engine, 0).await;
    }

    #[tokio::test]
    async fn a_staged_stream_keeps_its_file_and_counts_its_bytes() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        let empty = Ok(ClassifyChunk { payload: None });
        let chunks = futures::stream::iter([data_chunk(b"ab"), empty, data_chunk(b"cde")]);
        let (staged, total, _) = svc.stage_stream(chunks, None, None).await.unwrap();
        assert_eq!(total, 5);
        assert_eq!(std::fs::read(staged.path()).unwrap(), b"abcde");
        staged.discard().await;
        assert_eq!(uploads(&f.engine), 0);
    }

    #[tokio::test]
    async fn a_refused_stream_leaves_no_upload() {
        let f = fixture_with("[limits]\nmax_download = \"1kb\"\n").await;
        let svc = InferenceService::new(f.engine.clone());
        let init = || {
            Ok(ClassifyChunk {
                payload: Some(Payload::Init(apollo_proto::ClassifyStreamInit::default())),
            })
        };
        let cases: [(&str, Vec<_>, tonic::Code); 5] = [
            ("no frames", vec![], tonic::Code::InvalidArgument),
            (
                "only empty frames",
                vec![Ok(ClassifyChunk { payload: None })],
                tonic::Code::InvalidArgument,
            ),
            (
                "a second init frame",
                vec![data_chunk(b"abc"), init()],
                tonic::Code::InvalidArgument,
            ),
            (
                "more than the upload limit",
                vec![data_chunk(&[0; 600]), data_chunk(&[0; 600])],
                tonic::Code::ResourceExhausted,
            ),
            (
                "a client error mid-upload",
                vec![
                    data_chunk(b"abc"),
                    Err(Status::cancelled("client went away")),
                ],
                tonic::Code::Cancelled,
            ),
        ];
        for (what, chunks, code) in cases {
            let refused = svc
                .stage_stream(futures::stream::iter(chunks), None, None)
                .await
                .map(|(_, total, _)| total)
                .unwrap_err();
            assert_eq!(refused.code(), code, "{what}: {refused}");
            assert_eq!(uploads(&f.engine), 0, "{what}");
        }
    }

    fn uploads(engine: &Engine) -> usize {
        std::fs::read_dir(engine.upload_dir()).map_or(0, Iterator::count)
    }

    #[tokio::test]
    async fn bad_requests_are_rejected_and_leave_no_upload() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        let code = |r: Result<Response<Task>, Status>| r.unwrap_err().code();

        // No such model: refused before the inline content is staged.
        let err = code(
            svc.classify(Request::new(classify_data(&["nope"], "")))
                .await,
        );
        assert_eq!(err, tonic::Code::InvalidArgument);
        assert_eq!(uploads(&f.engine), 0);

        let mut no_media = classify_data(&["m"], "");
        no_media.input = None;
        let mut no_run = classify_data(&["m"], "");
        no_run.run = None;
        let mut long_wait = classify_data(&["m"], "");
        long_wait.wait_seconds = 301;
        let mut big_metadata = classify_data(&["m"], "");
        big_metadata.metadata = (0..17).map(|i| (format!("k{i}"), String::new())).collect();
        for req in [no_media, no_run, long_wait, big_metadata] {
            assert_eq!(
                code(svc.classify(Request::new(req)).await),
                tonic::Code::InvalidArgument
            );
        }
        assert_eq!(uploads(&f.engine), 0);
    }

    /// Over `[app].max_memory` (any process is over 1kb), so every submission
    /// is refused as overloaded.
    const OVER_MEMORY: &str = r#"
        [app]
        max_memory = "1kb"
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
    "#;

    #[tokio::test]
    async fn an_overloaded_instance_refuses_inline_content_before_staging_it() {
        let f = fixture_with(OVER_MEMORY).await;
        let svc = InferenceService::new(f.engine.clone());
        let status = svc
            .classify(Request::new(classify_data(&["nsfw"], "")))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::ResourceExhausted);
        assert_eq!(
            status.metadata().get(OVERLOADED_HEADER).unwrap(),
            "memory",
            "{status:?}"
        );
        assert_eq!(uploads(&f.engine), 0, "nothing was written to disk");
    }

    #[tokio::test]
    async fn refusals_tell_a_proxy_whether_another_instance_may_take_them() {
        let f = fixture_with(OVER_MEMORY).await;
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(serve_with_shutdown(
            f.engine.clone(),
            addr,
            async {
                let _ = stopped.await;
            },
            AuthInterceptor::disabled(),
            None,
        ));
        let mut client = loop {
            match apollo_proto::inference_client::InferenceClient::connect(format!("http://{addr}"))
                .await
            {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };

        // Overloaded: tagged with the reason, so it may go to another instance.
        let status = client
            .classify(classify_data(&["nsfw"], ""))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::ResourceExhausted);
        assert_eq!(status.metadata().get(OVERLOADED_HEADER).unwrap(), "memory");
        assert!(status.metadata().get("grpc-retry-pushback-ms").is_none());

        // Too large: every instance would refuse it, so no tag and no retries.
        let big = too_large("content exceeds the 1-byte limit".into());
        assert_eq!(big.code(), tonic::Code::ResourceExhausted);
        assert_eq!(big.metadata().get("grpc-retry-pushback-ms").unwrap(), "-1");
        assert!(big.metadata().get(OVERLOADED_HEADER).is_none());
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn a_repeat_during_the_first_store_gets_the_task_not_a_refusal() {
        // One nsfw input at a time, so the first submission's reservation fills
        // the model's limit while its task is being stored.
        let dir = tempfile::tempdir().unwrap();
        let mut config: Config = apollo_config::load::from_str(
            "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\nmax_pending = 1\n",
        )
        .unwrap();
        config.validate().unwrap();
        config.database = DatabaseConfig {
            sqlite: Some(SqliteConfig {
                path: dir.path().join("t.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let (held, release) = apollo_engine::testing::HeldCreate::new(storage.clone(), false);
        let engine = Engine::new(Arc::new(config), Arc::new(held), None);
        let svc = InferenceService::new(engine.clone());

        // The first caller gives up while its task is being stored.
        let first = Submission {
            input: Input::Image(Url {
                main: "file:///nonexistent/apollo-test.png".into(),
                fallback: None,
            }),
            run: Run::Models(vec!["nsfw".into()]),
            metadata: Default::default(),
            request_id: Some("r".into()),
            content_hash: None,
        };
        let gave_up =
            tokio::time::timeout(Duration::from_millis(100), engine.submit(first, None)).await;
        assert!(gave_up.is_err());

        // Its repeat, with inline content, waits for that store instead of
        // being refused by the first one's reservation.
        let repeat = tokio::spawn(async move {
            svc.classify(Request::new(classify_data(&["nsfw"], "r")))
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!repeat.is_finished());
        release.add_permits(1);
        let task = tokio::time::timeout(Duration::from_secs(10), repeat)
            .await
            .expect("the repeat finished")
            .unwrap()
            .expect("the first task, not RESOURCE_EXHAUSTED")
            .into_inner();
        let stored = storage.find_task_by_request(None, "r").await.unwrap();
        assert_eq!(Some(task.id), stored);
        assert_eq!(uploads(&engine), 0, "a repeat stages nothing");
    }

    const NSFW: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n";

    /// A config with the TOML given and `[database] timeout = 1`, over a temp
    /// SQLite database in `dir`, and that database's store.
    async fn one_second_db(dir: &tempfile::TempDir, toml: &str) -> (Config, Arc<dyn Storage>) {
        let mut config: Config =
            apollo_config::load::from_str(&format!("[database]\ntimeout = 1\n{toml}")).unwrap();
        config.validate().unwrap();
        config.database.sqlite = Some(SqliteConfig {
            path: dir.path().join("t.db").to_string_lossy().into_owned(),
            ..Default::default()
        });
        config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
        let storage = apollo_storage::open(&config.database).await.unwrap();
        (config, storage)
    }

    /// The only task in `storage` once it has finished, within 10 s.
    async fn finished_task(storage: &Arc<dyn Storage>) -> apollo_domain::Task {
        let query = apollo_storage::TaskQuery {
            owner: None,
            states: vec![],
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ids: Vec<String> = storage
                .list_tasks(&query)
                .await
                .unwrap()
                .tasks
                .into_iter()
                .map(|t| t.id)
                .collect();
            if let [id] = ids.as_slice()
                && let Some(task) = storage.get_task(id).await.unwrap()
                && matches!(
                    task.state,
                    TaskState::Completed | TaskState::Failed | TaskState::Cancelled
                )
            {
                return task;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no single finished task: {ids:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `call`'s outcome, which must come within 5 s (the limit is 1 s).
    async fn soon<T>(what: &str, call: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .unwrap_or_else(|_| panic!("{what} still waiting after 5 s"))
    }

    fn unavailable(status: &Status, what: &str) {
        assert_eq!(status.code(), tonic::Code::Unavailable, "{what}: {status}");
    }

    #[tokio::test]
    async fn calls_are_unavailable_while_the_database_stalls_and_their_work_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (config, storage) = one_second_db(&dir, NSFW).await;
        let (stalled, gate) = apollo_engine::testing::Stalled::new(storage.clone());
        let engine = Engine::new(Arc::new(config), Arc::new(stalled), None);
        let svc = InferenceService::new(engine.clone());

        gate.shut();
        let id = || "no-such-task".to_string();
        let get = svc.get_task(Request::new(GetTaskRequest {
            task_id: id(),
            ..Default::default()
        }));
        unavailable(&soon("GetTask", get).await.unwrap_err(), "GetTask");
        let list = svc.list_tasks(Request::new(ListTasksRequest::default()));
        unavailable(&soon("ListTasks", list).await.unwrap_err(), "ListTasks");
        let watch = svc.watch_task(Request::new(WatchTaskRequest {
            task_id: id(),
            ..Default::default()
        }));
        let watch = soon("WatchTask", watch).await;
        unavailable(&watch.err().expect("WatchTask fails"), "WatchTask");
        let cancel = svc.cancel_task(Request::new(CancelTaskRequest { task_id: id() }));
        unavailable(&soon("CancelTask", cancel).await.unwrap_err(), "CancelTask");

        // A Classify of inline content gets as far as storing its task, which
        // its store task does once the database answers. The upload stays.
        let classify = svc.classify(Request::new(classify_data(&["nsfw"], "")));
        unavailable(&soon("Classify", classify).await.unwrap_err(), "Classify");
        assert_eq!(uploads(&engine), 1, "the upload stays with its task");

        gate.open();
        let task = finished_task(&storage).await;
        let error = task.items[0].error.clone().expect("the item failed");
        assert_eq!(
            error.kind,
            ErrorKind::Decode,
            "the task read its upload (3 bytes, not an image): {}",
            error.message
        );
    }

    #[tokio::test]
    async fn a_classify_dropped_while_its_task_is_stored_leaves_the_upload_to_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let (config, storage) = one_second_db(&dir, NSFW).await;
        let (stalled, gate) = apollo_engine::testing::Stalled::new(storage.clone());
        let engine = Engine::new(Arc::new(config), Arc::new(stalled), None);
        let svc = InferenceService::new(engine.clone());

        gate.shut();
        let classify = tokio::spawn(async move {
            svc.classify(Request::new(classify_data(&["nsfw"], "")))
                .await
                .map(|_| ())
        });
        staged(&engine, 1).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The client goes away while the task is being stored.
        classify.abort();
        assert!(classify.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(uploads(&engine), 1, "the upload stays with its task");

        gate.open();
        let task = finished_task(&storage).await;
        let error = task.items[0].error.clone().expect("the item failed");
        assert_eq!(
            error.kind,
            ErrorKind::Decode,
            "the task read its upload (3 bytes, not an image): {}",
            error.message
        );
    }

    #[test]
    fn a_process_that_stops_while_a_task_is_stored_leaves_its_upload() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (engine, _gate) = runtime.block_on(async {
            let (config, storage) = one_second_db(&dir, NSFW).await;
            let (stalled, gate) = apollo_engine::testing::Stalled::new(storage);
            let engine = Engine::new(Arc::new(config), Arc::new(stalled), None);
            let svc = InferenceService::new(engine.clone());
            gate.shut();
            tokio::spawn(async move {
                svc.classify(Request::new(classify_data(&["nsfw"], "")))
                    .await
                    .map(|_| ())
            });
            staged(&engine, 1).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            (engine, gate)
        });
        drop(runtime);
        assert_eq!(uploads(&engine), 1, "the stored task may read it");
    }

    #[tokio::test]
    async fn a_classify_told_unavailable_still_runs_its_task_which_a_retry_gets() {
        use apollo_proto::{Media, ModelList, classify_request, media};
        let dir = tempfile::tempdir().unwrap();
        let (config, storage) = one_second_db(&dir, NSFW).await;
        // The database is slow to store the task.
        let (held, release) = apollo_engine::testing::HeldCreate::new(storage.clone(), false);
        let engine = Engine::new(Arc::new(config), Arc::new(held), None);
        let svc = InferenceService::new(engine.clone());
        let request = || ClassifyRequest {
            input: Some(classify_request::Input::Media(Media {
                kind: apollo_proto::MediaKind::Image as i32,
                source: Some(media::Source::Url(
                    "file:///nonexistent/apollo-test.png".into(),
                )),
                fallback_url: String::new(),
            })),
            run: Some(classify_request::Run::Models(ModelList {
                names: vec!["nsfw".into()],
            })),
            request_id: "r".into(),
            ..Default::default()
        };

        let first = svc.classify(Request::new(request()));
        unavailable(&soon("Classify", first).await.unwrap_err(), "Classify");
        // A retry meanwhile waits for that store, and gives up too.
        let retry = svc.classify(Request::new(request()));
        unavailable(&soon("the retry", retry).await.unwrap_err(), "the retry");
        assert_eq!(storage.find_task_by_request(None, "r").await.unwrap(), None);

        // Once the database takes it, the task is stored and runs, and a retry
        // gets that task rather than making another.
        release.add_permits(1);
        let task = finished_task(&storage).await;
        assert_eq!(task.request_id.as_deref(), Some("r"));
        let again = svc
            .classify(Request::new(request()))
            .await
            .expect("the stored task")
            .into_inner();
        assert_eq!(again.id, task.id);
        assert_eq!(finished_task(&storage).await.id, task.id, "still one task");
    }

    #[tokio::test]
    async fn size_limits_tell_clients_not_to_retry_anywhere() {
        let f = fixture_with(
            r#"
            [limits]
            max_download = "1b"
            [models.nsfw]
            architecture = "vit"
            repo = "test/nsfw"
            "#,
        )
        .await;
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(serve_with_shutdown(
            f.engine.clone(),
            addr,
            async {
                let _ = stopped.await;
            },
            AuthInterceptor::disabled(),
            None,
        ));
        let mut client = loop {
            match apollo_proto::inference_client::InferenceClient::connect(format!("http://{addr}"))
                .await
            {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        let too_large = |status: Status| {
            assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{status:?}");
            assert_eq!(
                status.metadata().get("grpc-retry-pushback-ms").unwrap(),
                "-1"
            );
            assert!(status.metadata().get(OVERLOADED_HEADER).is_none());
        };

        // Inline content (3 bytes) over the 1-byte cap.
        too_large(
            client
                .classify(classify_data(&["nsfw"], ""))
                .await
                .unwrap_err(),
        );
        // Inline content within the cap, announced as over it: refused the
        // same way as a stream announced so.
        let mut inline = classify_data(&["nsfw"], "");
        if let Some(apollo_proto::classify_request::Input::Media(m)) = &mut inline.input {
            m.source = Some(apollo_proto::media::Source::Data(vec![7]));
        }
        inline.expected_size = 2;
        let status = client.classify(inline).await.unwrap_err();
        assert!(status.message().contains("expected_size 2"), "{status:?}");
        too_large(status);
        // A stream that passes its init check, then goes over the cap.
        use apollo_proto::{ClassifyChunk, ClassifyStreamInit, ModelList, classify_stream_init};
        let chunks = vec![
            ClassifyChunk {
                payload: Some(Payload::Init(ClassifyStreamInit {
                    kind: apollo_proto::MediaKind::Image as i32,
                    run: Some(classify_stream_init::Run::Models(ModelList {
                        names: vec!["nsfw".into()],
                    })),
                    ..Default::default()
                })),
            },
            ClassifyChunk {
                payload: Some(Payload::Data(vec![1, 2, 3])),
            },
        ];
        too_large(
            client
                .classify_stream(futures::stream::iter(chunks))
                .await
                .unwrap_err(),
        );
        // An announced size over the cap: refused on the init frame alone,
        // without waiting for content that never comes.
        use futures::StreamExt;
        let announced = futures::stream::iter(vec![ClassifyChunk {
            payload: Some(Payload::Init(ClassifyStreamInit {
                kind: apollo_proto::MediaKind::Image as i32,
                run: Some(classify_stream_init::Run::Models(ModelList {
                    names: vec!["nsfw".into()],
                })),
                expected_size: 2,
                ..Default::default()
            })),
        }])
        .chain(futures::stream::pending());
        let status =
            tokio::time::timeout(Duration::from_secs(10), client.classify_stream(announced))
                .await
                .expect("refused before any content")
                .unwrap_err();
        assert!(status.message().contains("expected_size 2"), "{status:?}");
        too_large(status);
        assert_eq!(uploads(&f.engine), 0);
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn a_repeated_request_id_returns_the_callers_existing_task() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        let mut earlier = stored_task("earlier", Some("alice"));
        earlier.request_id = Some("upload-42".into());
        earlier.metadata = [("ref".to_string(), "42".to_string())].into();
        f.storage.create_task(&earlier, None, None).await.unwrap();

        let task = svc
            .classify(as_caller(
                classify_data(&["m"], "upload-42"),
                Some("alice"),
                false,
            ))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(task.id, "earlier");
        assert_eq!(task.request_id, "upload-42");
        assert_eq!(task.metadata["ref"], "42");
        assert_eq!(task.state(), apollo_proto::TaskState::Queued);
        assert_eq!(uploads(&f.engine), 0, "a repeat stages nothing");

        // Bob's request with the same key is his own (and fails validation).
        let err = svc
            .classify(as_caller(
                classify_data(&["m"], "upload-42"),
                Some("bob"),
                false,
            ))
            .await
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }

    /// Serve `engine` on a free local port, unauthenticated: a client for it,
    /// and the sender that stops it.
    async fn served(
        engine: &Engine,
    ) -> (
        apollo_proto::inference_client::InferenceClient<tonic::transport::Channel>,
        oneshot::Sender<()>,
    ) {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(serve_with_shutdown(
            engine.clone(),
            addr,
            async {
                let _ = stopped.await;
            },
            AuthInterceptor::disabled(),
            None,
        ));
        let client = loop {
            match apollo_proto::inference_client::InferenceClient::connect(format!("http://{addr}"))
                .await
            {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        (client, stop)
    }

    /// A `ClassifyStream` of `data` (in 3-byte frames) for `nsfw`, with the
    /// init `edit` makes.
    fn stream_of(
        data: &[u8], edit: impl FnOnce(&mut apollo_proto::ClassifyStreamInit),
    ) -> impl futures::Stream<Item = ClassifyChunk> + Send + 'static {
        use apollo_proto::{ClassifyStreamInit, ModelList, classify_stream_init};
        let mut init = ClassifyStreamInit {
            kind: apollo_proto::MediaKind::Image as i32,
            run: Some(classify_stream_init::Run::Models(ModelList {
                names: vec!["nsfw".into()],
            })),
            ..Default::default()
        };
        edit(&mut init);
        let mut chunks = vec![ClassifyChunk {
            payload: Some(Payload::Init(init)),
        }];
        chunks.extend(data.chunks(3).map(|c| ClassifyChunk {
            payload: Some(Payload::Data(c.to_vec())),
        }));
        futures::stream::iter(chunks)
    }

    fn blake3_hex(data: &[u8]) -> String {
        blake3::hash(data).to_hex().to_string()
    }

    #[tokio::test]
    async fn an_upload_is_checked_against_its_expected_hash_and_size() {
        let f = fixture_with(NSFW).await;
        let (mut client, stop) = served(&f.engine).await;
        // Not an image: an accepted task fails at decode, before any model.
        let data = b"not an image, eleven bytes over".to_vec();
        let hash = blake3_hex(&data);
        let size = data.len() as u64;
        let refused = |r: Result<tonic::Response<Task>, Status>| {
            let status = r.unwrap_err();
            assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");
            status.message().to_string()
        };

        // Fewer bytes than expected.
        let short = refused(
            client
                .classify_stream(stream_of(&data, |i| i.expected_size = size + 1))
                .await,
        );
        assert!(short.contains(&format!("received {size} bytes")), "{short}");
        // More bytes than expected: refused as soon as they arrive.
        let long = refused(
            client
                .classify_stream(stream_of(&data, |i| i.expected_size = size - 1))
                .await,
        );
        assert!(long.contains("more than expected_size"), "{long}");
        // Other content than expected: the message names the received hash.
        let other = refused(
            client
                .classify_stream(stream_of(&data, |i| {
                    i.expected_blake3 = blake3_hex(b"something else");
                    i.expected_size = size;
                }))
                .await,
        );
        assert!(other.contains("does not match expected_blake3"), "{other}");
        assert!(other.contains(&hash), "{other}");
        // Not a BLAKE3 hash.
        refused(
            client
                .classify_stream(stream_of(&data, |i| i.expected_blake3 = "abc".into()))
                .await,
        );
        // Inline content is checked the same way.
        let mut inline = classify_data(&["nsfw"], "");
        inline.expected_blake3 = blake3_hex(b"something else");
        refused(client.classify(inline).await);
        let mut inline = classify_data(&["nsfw"], "");
        inline.expected_size = 4;
        refused(client.classify(inline).await);
        // A URL's content isn't in the request to check.
        let mut url = classify_data(&["nsfw"], "");
        if let Some(apollo_proto::classify_request::Input::Media(m)) = &mut url.input {
            m.source = Some(apollo_proto::media::Source::Url("https://x/a.png".into()));
        }
        url.expected_size = 3;
        let msg = refused(client.classify(url).await);
        assert!(msg.contains("only apply to `media.data`"), "{msg}");
        assert_eq!(uploads(&f.engine), 0, "a refused upload is not kept");
        let all = apollo_storage::TaskQuery {
            owner: None,
            states: vec![],
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        };
        let queued = f.storage.list_tasks(&all).await.unwrap().tasks;
        assert!(queued.is_empty(), "nothing was queued: {queued:?}");

        // The content expected, in either case: the task has its hash from
        // the start.
        let task = client
            .classify_stream(stream_of(&data, |i| {
                i.expected_blake3 = hash.to_ascii_uppercase();
                i.expected_size = size;
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(task.content_hash, hash);
        let stored = f.storage.get_task(&task.id).await.unwrap().unwrap();
        assert_eq!(stored.items[0].content_hash.as_deref(), Some(hash.as_str()));
        // So does one with nothing to check, and inline content.
        let task = client
            .classify_stream(stream_of(&data, |_| {}))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(task.content_hash, hash);
        let mut inline = classify_data(&["nsfw"], "");
        inline.expected_blake3 = blake3_hex(&[1, 2, 3]);
        inline.expected_size = 3;
        let task = client.classify(inline).await.unwrap().into_inner();
        assert_eq!(task.content_hash, blake3_hex(&[1, 2, 3]));
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn a_repeated_request_id_with_other_content_is_refused() {
        let f = fixture_with(NSFW).await;
        let (mut client, stop) = served(&f.engine).await;
        let data = vec![1, 2, 3];
        let first = client
            .classify_stream(stream_of(&data, |i| i.request_id = "upload-7".into()))
            .await
            .unwrap()
            .into_inner();

        // The same content again: the same task.
        let same = client
            .classify_stream(stream_of(&data, |i| {
                i.request_id = "upload-7".into();
                i.expected_blake3 = blake3_hex(&data);
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(same.id, first.id);
        let mut inline = classify_data(&["nsfw"], "upload-7");
        inline.expected_blake3 = blake3_hex(&data);
        assert_eq!(
            client.classify(inline).await.unwrap().into_inner().id,
            first.id
        );

        // Other content under the same key: refused before it is read.
        let status = client
            .classify_stream(stream_of(&[4, 5, 6], |i| {
                i.request_id = "upload-7".into();
                i.expected_blake3 = blake3_hex(&[4, 5, 6]);
            }))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
        assert_eq!(
            status.message(),
            "request_id 'upload-7' was already used for other content"
        );
        let mut inline = classify_data(&["nsfw"], "upload-7");
        if let Some(apollo_proto::classify_request::Input::Media(m)) = &mut inline.input {
            m.source = Some(apollo_proto::media::Source::Data(vec![4, 5, 6]));
        }
        inline.expected_blake3 = blake3_hex(&[4, 5, 6]);
        let status = client.classify(inline).await.unwrap_err();
        assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");

        // Inline content is held to its own expectations first: the same
        // content with a wrong expected hash is a bad request, not a reuse;
        // other content expected to be the earlier one is refused too.
        let mut inline = classify_data(&["nsfw"], "upload-7");
        inline.expected_blake3 = blake3_hex(&[4, 5, 6]);
        let status = client.classify(inline).await.unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");
        assert!(
            status.message().contains("does not match expected_blake3"),
            "{status:?}"
        );
        let mut inline = classify_data(&["nsfw"], "upload-7");
        if let Some(apollo_proto::classify_request::Input::Media(m)) = &mut inline.input {
            m.source = Some(apollo_proto::media::Source::Data(vec![4, 5, 6]));
        }
        inline.expected_blake3 = blake3_hex(&data);
        let status = client.classify(inline).await.unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{status:?}");

        // Without an expected hash a repeat is answered as before.
        let repeat = client
            .classify_stream(stream_of(&[4, 5, 6], |i| i.request_id = "upload-7".into()))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(repeat.id, first.id);

        // A task whose content isn't known yet (a URL not fetched yet) is
        // returned whatever is expected.
        let mut earlier = stored_task("earlier", None);
        earlier.request_id = Some("by-url".into());
        f.storage.create_task(&earlier, None, None).await.unwrap();
        let task = client
            .classify_stream(stream_of(&data, |i| {
                i.request_id = "by-url".into();
                i.expected_blake3 = blake3_hex(&[9]);
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(task.id, "earlier");
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn list_tasks_shows_callers_their_own_tasks() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        for (id, owner) in [("a1", "alice"), ("a2", "alice"), ("b1", "bob")] {
            f.storage
                .create_task(&stored_task(id, Some(owner)), None, None)
                .await
                .unwrap();
        }
        let list = |subject: Option<&str>, admin: bool, req: ListTasksRequest| {
            let svc = svc.clone();
            let req = as_caller(req, subject, admin);
            async move {
                let page = svc.list_tasks(req).await.unwrap().into_inner();
                let mut ids: Vec<String> = page.tasks.into_iter().map(|t| t.id).collect();
                ids.sort();
                (ids, page.next_page_token)
            }
        };

        let (ids, _) = list(Some("alice"), false, Default::default()).await;
        assert_eq!(ids, ["a1", "a2"]);
        let (ids, _) = list(Some("ops"), true, Default::default()).await;
        assert_eq!(ids, ["a1", "a2", "b1"]);
        let (ids, _) = list(None, false, Default::default()).await;
        assert_eq!(ids.len(), 3);

        // One at a time: two pages, then no token.
        let mut seen = Vec::new();
        let mut token = String::new();
        loop {
            let req = ListTasksRequest {
                page_size: 1,
                page_token: token,
                ..Default::default()
            };
            let (ids, next) = list(Some("alice"), false, req).await;
            seen.extend(ids);
            if next.is_empty() {
                break;
            }
            token = next;
        }
        seen.sort();
        assert_eq!(seen, ["a1", "a2"]);

        let bad = ListTasksRequest {
            page_token: "garbage".into(),
            ..Default::default()
        };
        let err = svc.list_tasks(Request::new(bad)).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn watch_task_streams_until_the_task_finishes() {
        use futures::StreamExt;
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        f.storage
            .create_task(&stored_task("w", Some("alice")), None, None)
            .await
            .unwrap();
        let watch = |subject| {
            let req = WatchTaskRequest {
                task_id: "w".into(),
                view: 0,
            };
            as_caller(req, Some(subject), false)
        };

        // Someone else's task is not found.
        let err = svc.watch_task(watch("bob")).await.err().unwrap();
        assert_eq!(err.code(), tonic::Code::NotFound);

        let mut stream = svc.watch_task(watch("alice")).await.unwrap().into_inner();
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(first.state(), apollo_proto::TaskState::Queued);
        f.engine.cancel("w").await.unwrap();
        // Announced: sooner than a watch would read the task again anyway.
        let last = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
            .await
            .expect("the cancel arrives at once")
            .unwrap()
            .unwrap();
        assert_eq!(last.state(), apollo_proto::TaskState::Cancelled);
        assert!(stream.next().await.is_none(), "the stream ends");
    }

    #[tokio::test]
    async fn a_deleted_task_stays_as_a_tombstone_whose_key_is_refused() {
        use futures::StreamExt;
        let f = fixture_with(NSFW).await;
        let svc = InferenceService::new(f.engine.clone());
        let mut done = stored_task("alice-task", Some("alice"));
        done.state = TaskState::Completed;
        done.items[0].state = apollo_domain::ItemState::Completed;
        done.request_id = Some("order-1".into());
        done.metadata.insert("record".into(), "1".into());
        f.storage.create_task(&done, None, None).await.unwrap();
        let delete = |id: &str, subject: Option<&str>| {
            as_caller(DeleteTaskRequest { task_id: id.into() }, subject, false)
        };

        // Someone else's task, or no task: NOT_FOUND alike, nothing deleted.
        let other = svc
            .delete_task(delete("alice-task", Some("bob")))
            .await
            .unwrap_err();
        let missing = svc
            .delete_task(delete("no-such", Some("bob")))
            .await
            .unwrap_err();
        assert_eq!(other.code(), tonic::Code::NotFound);
        assert_eq!(
            other.message().replace("alice-task", "<id>"),
            missing.message().replace("no-such", "<id>")
        );
        assert_eq!(
            f.storage
                .get_task("alice-task")
                .await
                .unwrap()
                .unwrap()
                .state,
            TaskState::Completed
        );

        // The owner deletes it: the tombstone comes back, again on a repeat.
        let tomb = svc
            .delete_task(delete("alice-task", Some("alice")))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(tomb.state(), apollo_proto::TaskState::Deleted);
        assert!(tomb.results.is_empty() && tomb.metadata.is_empty());
        assert_eq!(tomb.request_id, "order-1");
        assert!(tomb.created_at.is_some() && tomb.updated_at.is_some());
        assert_eq!(tomb.finished_at, None);
        let again = svc
            .delete_task(delete("alice-task", Some("alice")))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(again, tomb);

        // GetTask and CancelTask show it as it is, to its owner only.
        let got = svc
            .get_task(as_caller(get("alice-task"), Some("alice"), false))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(got, tomb);
        let err = svc
            .get_task(as_caller(get("alice-task"), Some("bob"), false))
            .await
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::NotFound);
        let cancel = CancelTaskRequest {
            task_id: "alice-task".into(),
        };
        let cancelled = svc
            .cancel_task(as_caller(cancel, Some("alice"), false))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(cancelled, tomb);

        // A watch yields it once, and ends.
        let watch = WatchTaskRequest {
            task_id: "alice-task".into(),
            view: 0,
        };
        let mut stream = svc
            .watch_task(as_caller(watch, Some("alice"), false))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(stream.next().await.unwrap().unwrap(), tomb);
        assert!(stream.next().await.is_none(), "the stream ends");

        // Listed only when DELETED is asked for.
        let list = |states: Vec<i32>| {
            let svc = svc.clone();
            async move {
                let req = ListTasksRequest {
                    states,
                    ..Default::default()
                };
                svc.list_tasks(as_caller(req, Some("alice"), false))
                    .await
                    .unwrap()
                    .into_inner()
                    .tasks
            }
        };
        assert!(list(Vec::new()).await.is_empty());
        assert_eq!(
            list(vec![apollo_proto::TaskState::Deleted as i32]).await,
            [tomb]
        );

        // Its key is refused, before any content is staged.
        let status = svc
            .classify(as_caller(
                classify_data(&["nsfw"], "order-1"),
                Some("alice"),
                false,
            ))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
        assert_eq!(
            status.message(),
            "task 'alice-task' was deleted; use a new request_id"
        );
        assert_eq!(uploads(&f.engine), 0, "no upload is kept");
        // Another subject's same key is a task of its own.
        let bobs = svc
            .classify(as_caller(
                classify_data(&["nsfw"], "order-1"),
                Some("bob"),
                false,
            ))
            .await
            .unwrap()
            .into_inner();
        assert_ne!(bobs.id, "alice-task");
    }

    #[tokio::test]
    async fn an_upload_for_a_task_deleted_while_it_arrived_is_refused_and_removed() {
        let f = fixture_with(NSFW).await;
        let svc = InferenceService::new(f.engine.clone());
        let mut done = stored_task("gone", Some("alice"));
        done.request_id = Some("order-1".into());
        f.storage.create_task(&done, None, None).await.unwrap();
        // Past the check before the content is read: it is staged already.
        let (staged, file) = svc.create_upload().await.unwrap();
        let path = staged.path().to_path_buf();
        drop(file);
        f.engine.delete_task("gone").await.unwrap();
        let status = svc
            .accept(
                Input::Bytes {
                    path: path.clone(),
                    kind: apollo_domain::MediaKind::Image,
                },
                Some(staged),
                None,
                Accept::new(
                    Some("alice".into()),
                    Run::Models(vec!["nsfw".into()]),
                    BTreeMap::new(),
                    "order-1".into(),
                    0,
                    0,
                )
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
        assert!(!path.exists(), "the staged upload is removed");
    }

    #[tokio::test]
    async fn a_stream_with_a_deleted_tasks_key_is_refused_before_its_content() {
        let f = fixture_with(NSFW).await;
        let (mut client, stop) = served(&f.engine).await;
        let data = vec![1, 2, 3];
        let first = client
            .classify_stream(stream_of(&data, |i| i.request_id = "upload-9".into()))
            .await
            .unwrap()
            .into_inner();
        f.engine.delete_task(&first.id).await.unwrap();
        // Its upload went with it.
        for _ in 0..200 {
            if uploads(&f.engine) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(uploads(&f.engine), 0);

        let status = client
            .classify_stream(stream_of(&data, |i| i.request_id = "upload-9".into()))
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::FailedPrecondition, "{status:?}");
        assert_eq!(
            status.message(),
            format!("task '{}' was deleted; use a new request_id", first.id)
        );
        assert_eq!(uploads(&f.engine), 0, "the repeat's content isn't staged");
        let got = client
            .get_task(GetTaskRequest {
                task_id: first.id.clone(),
                view: 0,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(got.state(), apollo_proto::TaskState::Deleted);
        // A new key is a new task.
        let next = client
            .classify_stream(stream_of(&data, |i| i.request_id = "upload-10".into()))
            .await
            .unwrap()
            .into_inner();
        assert_ne!(next.id, first.id);
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn list_models_reflects_the_config() {
        let f = fixture().await;
        let svc = InferenceService::new(f.engine.clone());
        let resp = svc
            .list_models(Request::new(ListModelsRequest {}))
            .await
            .unwrap()
            .into_inner();
        assert!(resp.models.is_empty() && resp.pipelines.is_empty());
    }

    // ------------------------------ TLS ------------------------------

    struct Pki {
        ca_pem: String,
        server: (String, String),
        client: (String, String),
    }

    /// A throwaway CA with a server certificate for 127.0.0.1 and a client
    /// certificate.
    fn make_pki() -> Pki {
        use rcgen::{
            BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose,
            IsCa, KeyPair,
        };
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "apollo test CA");
        let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();

        let leaf = |names: Vec<String>, usage: ExtendedKeyUsagePurpose| {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(names).unwrap();
            params.extended_key_usages = vec![usage];
            let cert = params.signed_by(&key, &ca).unwrap();
            (cert.pem(), key.serialize_pem())
        };
        Pki {
            ca_pem: ca.pem(),
            server: leaf(
                vec!["127.0.0.1".into()],
                ExtendedKeyUsagePurpose::ServerAuth,
            ),
            client: leaf(vec!["client".into()], ExtendedKeyUsagePurpose::ClientAuth),
        }
    }

    /// Serve the real API with `tls` on a free port; returns its https URL and
    /// a shutdown trigger.
    async fn serve_tls(engine: Engine, tls: TlsSettings) -> (String, oneshot::Sender<()>) {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(serve_with_shutdown(
            engine,
            addr,
            async {
                let _ = stopped.await;
            },
            AuthInterceptor::disabled(),
            Some(tls),
        ));
        for _ in 0..100 {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (format!("https://{addr}"), stop)
    }

    /// GetTask for an unknown id: `NOT_FOUND` proves the TLS session and the RPC
    /// both worked. A rejected handshake surfaces as a connection error or (with
    /// TLS 1.3, where the client certificate is checked after the client's side
    /// of the handshake) as a status other than `NOT_FOUND`.
    async fn probe(builder: apollo_client::ClientBuilder) -> Result<tonic::Code, String> {
        let client = builder.build().await.map_err(|e| e.to_string())?;
        match client.get_task("no-such-task").await {
            Err(apollo_client::ClientError::Status(s)) => Ok(s.code()),
            Err(e) => Err(e.to_string()),
            Ok(_) => Ok(tonic::Code::Ok),
        }
    }

    #[tokio::test]
    async fn serves_tls() {
        let f = fixture().await;
        let pki = make_pki();
        let (url, stop) = serve_tls(
            f.engine.clone(),
            TlsSettings {
                cert_pem: pki.server.0.clone().into(),
                key_pem: pki.server.1.clone().into(),
                client_ca_pem: None,
            },
        )
        .await;

        let trusted = apollo_client::Client::builder(&url).ca_certificate(pki.ca_pem.clone());
        assert_eq!(probe(trusted).await, Ok(tonic::Code::NotFound));
        // A client that does not trust the CA refuses the connection.
        assert!(probe(apollo_client::Client::builder(&url)).await.is_err());
        // Plaintext against a TLS port fails too.
        let plain = url.replace("https://", "http://");
        let outcome = probe(apollo_client::Client::builder(&plain)).await;
        assert_ne!(outcome, Ok(tonic::Code::NotFound));
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn mutual_tls_requires_a_client_certificate() {
        let f = fixture().await;
        let pki = make_pki();
        let (url, stop) = serve_tls(
            f.engine.clone(),
            TlsSettings {
                cert_pem: pki.server.0.clone().into(),
                key_pem: pki.server.1.clone().into(),
                client_ca_pem: Some(pki.ca_pem.clone().into()),
            },
        )
        .await;

        let base = || apollo_client::Client::builder(&url).ca_certificate(pki.ca_pem.clone());
        let outcome = probe(base()).await;
        assert_ne!(outcome, Ok(tonic::Code::NotFound), "no client certificate");
        let with_cert = base().client_identity(pki.client.0.clone(), pki.client.1.clone());
        assert_eq!(probe(with_cert).await, Ok(tonic::Code::NotFound));
        // A certificate from a different CA is rejected.
        let stranger = make_pki();
        let wrong = base().client_identity(stranger.client.0, stranger.client.1);
        let outcome = probe(wrong).await;
        assert_ne!(
            outcome,
            Ok(tonic::Code::NotFound),
            "foreign client certificate"
        );
        let _ = stop.send(());
    }

    #[tokio::test]
    async fn mutual_tls_holds_with_connection_age() {
        let f = fixture_with("[app]\nmax_connection_age_secs = 1\n").await;
        let pki = make_pki();
        let (url, stop) = serve_tls(
            f.engine.clone(),
            TlsSettings {
                cert_pem: pki.server.0.clone().into(),
                key_pem: pki.server.1.clone().into(),
                client_ca_pem: Some(pki.ca_pem.clone().into()),
            },
        )
        .await;

        let base = || apollo_client::Client::builder(&url).ca_certificate(pki.ca_pem.clone());
        let outcome = probe(base()).await;
        assert_ne!(outcome, Ok(tonic::Code::NotFound), "no client certificate");
        let client = base()
            .client_identity(pki.client.0.clone(), pki.client.1.clone())
            .build()
            .await
            .unwrap();
        let unknown = |r: Result<Task, apollo_client::ClientError>| match r {
            Err(apollo_client::ClientError::Status(s)) => s.code(),
            other => panic!("expected a status, got {other:?}"),
        };
        assert_eq!(
            unknown(client.get_task("no-such-task").await),
            tonic::Code::NotFound
        );
        // Past the age, the client reconnects over TLS by itself.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            unknown(client.get_task("no-such-task").await),
            tonic::Code::NotFound
        );
        let _ = stop.send(());
    }

    // ---------------------------- Stopping ----------------------------

    pub(crate) type Served = tokio::task::JoinHandle<Result<(), tonic::transport::Error>>;

    /// Serve the real API for `engine` on a free port as the app does, with a
    /// drain timeout of `timeout`; returns its URL, its address and the
    /// serving task.
    pub(crate) async fn serve_stoppable(
        engine: &Engine, timeout: Duration,
    ) -> (String, SocketAddr, Served) {
        serve_stoppable_with(engine, timeout, AuthInterceptor::disabled()).await
    }

    /// [`serve_stoppable`], authenticating callers with `auth`.
    pub(crate) async fn serve_stoppable_with(
        engine: &Engine, timeout: Duration, auth: AuthInterceptor,
    ) -> (String, SocketAddr, Served) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let health = Health::new(engine.lifecycle()).await;
        let serve = serve_on(engine.clone(), listener, health, auth, None);
        let lc = engine.lifecycle().clone();
        let stopped = async move { crate::serve_until_stopped(serve, &lc, || timeout).await };
        (format!("http://{addr}"), addr, tokio::spawn(stopped))
    }

    /// `served` ends, cleanly, within `limit`.
    pub(crate) async fn ends_within(served: Served, limit: Duration) {
        tokio::time::timeout(limit, served)
            .await
            .expect("the server stops in time")
            .unwrap()
            .unwrap();
    }

    async fn health_client(
        url: &str,
    ) -> tonic_health::pb::health_client::HealthClient<tonic::transport::Channel> {
        let channel = tonic::transport::Channel::from_shared(url.to_string())
            .unwrap()
            .connect()
            .await
            .unwrap();
        tonic_health::pb::health_client::HealthClient::new(channel)
    }

    fn health_request(name: &str) -> tonic_health::pb::HealthCheckRequest {
        tonic_health::pb::HealthCheckRequest {
            service: name.into(),
        }
    }

    /// An upload that sends a few bytes and then waits forever; its outcome.
    fn held_upload(
        client: apollo_client::Client,
    ) -> tokio::task::JoinHandle<Result<Task, apollo_client::ClientError>> {
        use futures::StreamExt;
        tokio::spawn(async move {
            let init = apollo_client::StreamInit::models(apollo_proto::MediaKind::Image, ["nsfw"]);
            let chunks =
                futures::stream::once(async { vec![1, 2, 3] }).chain(futures::stream::pending());
            client.classify_stream(init, chunks).await
        })
    }

    /// Wait (5 s at most) until `engine` has `n` uploads staged.
    async fn staged(engine: &Engine, n: usize) {
        for _ in 0..500 {
            if uploads(engine) == n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(uploads(engine), n, "staged uploads");
    }

    #[tokio::test]
    async fn an_open_health_watch_does_not_hold_the_drain() {
        let f = fixture().await;
        // No drain timeout: only the connections ending can end it.
        let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        let mut health = health_client(&url).await;
        let mut watch = health.watch(health_request("")).await.unwrap().into_inner();
        assert_eq!(
            watch.message().await.unwrap().unwrap().status(),
            Wire::Serving
        );

        let lc = f.engine.lifecycle();
        assert!(lc.drain());
        assert_eq!(
            watch.message().await.unwrap().unwrap().status(),
            Wire::NotServing
        );
        lc.stopping();
        // The stop clears the name, which ends the watch with OK.
        let end = tokio::time::timeout(Duration::from_secs(1), watch.message())
            .await
            .expect("the watch ends at the stop");
        assert!(end.unwrap().is_none());
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn calls_during_the_drain_delay_are_served() {
        let f = fixture_with(NSFW).await;
        f.storage
            .create_task(&stored_task("t", None), None, None)
            .await
            .unwrap();
        let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        let open = apollo_client::Client::connect(url.clone()).await.unwrap();
        let health = health_client(&url).await;

        assert!(f.engine.lifecycle().drain());
        // Calls on an open connection and on a new one are served.
        assert_eq!(open.get_task("t").await.unwrap().id, "t");
        let fresh = apollo_client::Client::connect(url.clone()).await.unwrap();
        assert_eq!(fresh.get_task("t").await.unwrap().id, "t");
        let task = fresh.classify(classify_data(&["nsfw"], "")).await.unwrap();
        assert!(!task.id.is_empty(), "a submission is accepted");
        // Health says not ready, but alive.
        let status = |name: &'static str| {
            let mut health = health.clone();
            async move {
                let answer = health.check(health_request(name)).await.unwrap();
                answer.into_inner().status()
            }
        };
        for _ in 0..100 {
            if status("readiness").await == Wire::NotServing {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(status("readiness").await, Wire::NotServing);
        assert_eq!(status("").await, Wire::NotServing);
        assert_eq!(status("liveness").await, Wire::Serving);

        f.engine.lifecycle().stopping();
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn the_grpc_port_refuses_connections_once_stopping() {
        let f = fixture_with(NSFW).await;
        let (url, addr, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        // A held upload keeps the server waiting past the stop.
        let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
        staged(&f.engine, 1).await;
        tokio::net::TcpStream::connect(addr)
            .await
            .expect("open before the stop");

        let lc = f.engine.lifecycle();
        lc.drain();
        lc.stopping();
        let stopped = std::time::Instant::now();
        loop {
            match tokio::net::TcpStream::connect(addr).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => break,
                outcome => {
                    assert!(
                        stopped.elapsed() < Duration::from_secs(1),
                        "still not refused: {outcome:?}"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        assert!(!served.is_finished(), "still waiting for the upload");

        lc.force();
        ends_within(served, Duration::from_secs(1)).await;
        let cut = tokio::time::timeout(Duration::from_secs(1), upload)
            .await
            .expect("the upload is cut")
            .unwrap();
        assert!(cut.is_err(), "{cut:?}");
    }

    #[tokio::test]
    async fn watch_task_ends_unavailable_at_stop() {
        use futures::StreamExt;
        let f = fixture().await;
        f.storage
            .create_task(&stored_task("w", None), None, None)
            .await
            .unwrap();
        let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        let client = apollo_client::Client::connect(url).await.unwrap();
        let mut watch = client
            .watch_task("w", apollo_proto::ResultView::Summary)
            .await
            .unwrap();
        let first = watch.next().await.unwrap().unwrap();
        assert_eq!(first.state(), apollo_proto::TaskState::Queued);

        let lc = f.engine.lifecycle();
        assert!(lc.drain());
        let quiet = tokio::time::timeout(Duration::from_millis(100), watch.next()).await;
        assert!(quiet.is_err(), "a drain doesn't end the watch");
        lc.stopping();
        let ended = tokio::time::timeout(Duration::from_secs(1), watch.next())
            .await
            .expect("the watch ends at the stop")
            .unwrap();
        match ended {
            Err(apollo_client::ClientError::Status(s)) => {
                assert_eq!(s.code(), tonic::Code::Unavailable);
                assert_eq!(s.message(), "server stopping; watch again");
            }
            other => panic!("expected UNAVAILABLE, got {other:?}"),
        }
        assert!(watch.next().await.is_none());
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn a_waiting_classify_returns_early_at_stop() {
        let f = fixture().await;
        let mut earlier = stored_task("earlier", None);
        earlier.request_id = Some("r".into());
        f.storage.create_task(&earlier, None, None).await.unwrap();
        let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        let client = apollo_client::Client::connect(url).await.unwrap();
        let waiting = tokio::spawn(async move {
            let request = ClassifyRequest {
                wait_seconds: 60,
                ..classify_data(&["m"], "r")
            };
            client.classify(request).await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        let lc = f.engine.lifecycle();
        assert!(lc.drain());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "a drain leaves it waiting");
        lc.stopping();
        let task = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("the wait ends at the stop")
            .unwrap()
            .unwrap();
        assert_eq!(task.id, "earlier");
        assert_eq!(task.state(), apollo_proto::TaskState::Queued);
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn the_drain_timeout_cuts_a_held_upload() {
        let f = fixture_with(NSFW).await;
        let timeout = Duration::from_millis(500);
        let (url, _, served) = serve_stoppable(&f.engine, timeout).await;
        let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
        staged(&f.engine, 1).await;

        let lc = f.engine.lifecycle();
        lc.drain();
        lc.stopping();
        let stopped = std::time::Instant::now();
        ends_within(served, Duration::from_secs(2)).await;
        assert!(stopped.elapsed() >= timeout, "{:?}", stopped.elapsed());
        let cut = tokio::time::timeout(Duration::from_secs(1), upload)
            .await
            .expect("the upload is cut with the server")
            .unwrap();
        assert!(cut.is_err(), "{cut:?}");
        // Its handler ended too, and removed what it staged.
        staged(&f.engine, 0).await;
    }

    #[tokio::test]
    async fn a_second_signal_skips_the_drain() {
        let f = fixture_with(NSFW).await;
        // No drain timeout: without the second signal it would wait.
        let (url, _, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
        staged(&f.engine, 1).await;

        let lc = f.engine.lifecycle();
        assert!(lc.drain());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!served.is_finished(), "draining");
        // What the app does on a second signal.
        assert!(!lc.drain());
        lc.force();
        ends_within(served, Duration::from_secs(1)).await;
        let cut = tokio::time::timeout(Duration::from_secs(1), upload)
            .await
            .expect("the upload is cut")
            .unwrap();
        assert!(cut.is_err(), "{cut:?}");
    }

    #[tokio::test]
    async fn a_stop_with_watches_open_exits_within_the_budget() {
        use futures::StreamExt;
        let f = fixture().await;
        f.storage
            .create_task(&stored_task("w", None), None, None)
            .await
            .unwrap();
        let (delay, timeout) = (Duration::from_millis(200), Duration::from_secs(15));
        let (url, _, served) = serve_stoppable(&f.engine, timeout).await;
        let client = apollo_client::Client::connect(url.clone()).await.unwrap();
        let mut task_watch = client
            .watch_task("w", apollo_proto::ResultView::Summary)
            .await
            .unwrap();
        task_watch.next().await.unwrap().unwrap();
        let mut health = health_client(&url).await;
        let mut health_watches = Vec::new();
        for name in ["", "readiness", "liveness"] {
            let mut w = health
                .watch(health_request(name))
                .await
                .unwrap()
                .into_inner();
            w.message().await.unwrap().unwrap();
            health_watches.push(w);
        }

        // The app's stop: drain, the delay, stopping, then the hand-back.
        let started = std::time::Instant::now();
        let lc = f.engine.lifecycle();
        assert!(lc.drain());
        tokio::time::sleep(delay).await;
        lc.stopping();
        // The watches end, so the server doesn't wait for the deadline.
        ends_within(served, Duration::from_secs(2)).await;
        assert!(f.engine.hand_back().await, "handed back in time");
        let budget = delay + timeout + apollo_engine::HAND_BACK_LIMIT;
        assert!(started.elapsed() < budget);
        assert!(
            started.elapsed() < delay + Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );

        match task_watch.next().await.unwrap() {
            Err(apollo_client::ClientError::Status(s)) => {
                assert_eq!(s.code(), tonic::Code::Unavailable);
            }
            other => panic!("expected UNAVAILABLE, got {other:?}"),
        }
        for mut w in health_watches {
            // A NOT_SERVING from the drain, then the end.
            while let Some(update) = w.message().await.unwrap() {
                assert_eq!(update.status(), Wire::NotServing);
            }
        }
    }

    // ------------------------- Connection age -------------------------

    /// [`serve_stoppable`] with no drain timeout and connections aging as
    /// `aging` says.
    async fn serve_aged(engine: &Engine, aging: Aging) -> (String, SocketAddr, Served) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let health = Health::new(engine.lifecycle()).await;
        let serve = serve_aging(
            engine.clone(),
            listener,
            health,
            AuthInterceptor::disabled(),
            None,
            Some(aging),
        );
        let lc = engine.lifecycle().clone();
        let stopped =
            async move { crate::serve_until_stopped(serve, &lc, || Duration::ZERO).await };
        (format!("http://{addr}"), addr, tokio::spawn(stopped))
    }

    /// A bare HTTP/2 client connection, to see the frames the server sends.
    struct H2(tokio::net::TcpStream);

    /// A frame from the server: type, flags, stream and payload.
    #[derive(Debug)]
    struct Frame {
        kind: u8,
        flags: u8,
        stream: u32,
        payload: Vec<u8>,
    }

    const DATA: u8 = 0;
    const HEADERS: u8 = 1;
    const GOAWAY: u8 = 7;
    const END_STREAM: u8 = 1;

    impl H2 {
        async fn open(addr: SocketAddr) -> Self {
            let mut io = tokio::net::TcpStream::connect(addr).await.unwrap();
            io.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
                .await
                .unwrap();
            let mut h2 = Self(io);
            h2.send(4, 0, 0, &[]).await.unwrap(); // SETTINGS
            h2
        }

        async fn send(
            &mut self, kind: u8, flags: u8, stream: u32, payload: &[u8],
        ) -> std::io::Result<()> {
            let mut frame = (payload.len() as u32).to_be_bytes()[1..].to_vec();
            frame.extend([kind, flags]);
            frame.extend(stream.to_be_bytes());
            frame.extend(payload);
            self.0.write_all(&frame).await
        }

        /// Call `path` with `message` on stream `id`, as a gRPC client does.
        async fn call(&mut self, id: u32, path: &str, message: &impl prost::Message) {
            let mut block = Vec::new();
            for (name, value) in [
                (":method", "POST"),
                (":scheme", "http"),
                (":path", path),
                (":authority", "apollo"),
                ("content-type", "application/grpc"),
                ("te", "trailers"),
            ] {
                // A literal field with a new name, not indexed (RFC 7541 6.2.2).
                block.push(0);
                block.push(name.len() as u8);
                block.extend(name.as_bytes());
                block.push(value.len() as u8);
                block.extend(value.as_bytes());
            }
            self.send(HEADERS, 0x4, id, &block).await.unwrap(); // END_HEADERS
            let body = message.encode_to_vec();
            let mut data = vec![0];
            data.extend((body.len() as u32).to_be_bytes());
            data.extend(body);
            self.send(DATA, END_STREAM, id, &data).await.unwrap();
        }

        /// The next frame, answering SETTINGS and PING and skipping their
        /// acks and window updates; `None` once the connection ends.
        async fn next(&mut self) -> Option<Frame> {
            use tokio::io::AsyncReadExt;
            loop {
                let mut head = [0u8; 9];
                self.0.read_exact(&mut head).await.ok()?;
                let len = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
                let mut payload = vec![0; len];
                self.0.read_exact(&mut payload).await.ok()?;
                let (kind, flags) = (head[3], head[4]);
                let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
                let ack = flags & 1 == 1;
                match kind {
                    4 if !ack => {
                        let _ = self.send(4, 1, 0, &[]).await;
                    }
                    6 if !ack => {
                        let _ = self.send(6, 1, 0, &payload).await;
                    }
                    4 | 6 | 8 => {}
                    _ => {
                        return Some(Frame {
                            kind,
                            flags,
                            stream,
                            payload,
                        });
                    }
                }
            }
        }
    }

    /// The error code of a GOAWAY frame.
    fn goaway_code(frame: &Frame) -> u32 {
        assert_eq!(frame.kind, GOAWAY, "{frame:?}");
        u32::from_be_bytes(frame.payload[4..8].try_into().unwrap())
    }

    #[tokio::test]
    async fn a_connection_older_than_the_age_gets_goaway() {
        let f = fixture_with("[app]\nmax_connection_age_secs = 1\n").await;
        let (url, addr, served) = serve_stoppable(&f.engine, Duration::ZERO).await;
        let opened = std::time::Instant::now();
        let mut h2 = H2::open(addr).await;
        let first = tokio::time::timeout(Duration::from_secs(3), h2.next())
            .await
            .expect("told to finish in time")
            .expect("before the connection ends");
        let at = opened.elapsed();
        assert_eq!(goaway_code(&first), 0, "NO_ERROR");
        // 1 s, give or take 10%.
        assert!(at >= Duration::from_millis(850), "{at:?}");
        // With nothing open on it, it then closes.
        let end = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(frame) = h2.next().await {
                assert_eq!(frame.kind, GOAWAY, "{frame:?}");
            }
        });
        end.await.expect("closed after the GOAWAY");

        // A client reconnects by itself, and the server keeps serving.
        f.storage
            .create_task(&stored_task("t", None), None, None)
            .await
            .unwrap();
        let client = apollo_client::Client::connect(url).await.unwrap();
        assert_eq!(client.get_task("t").await.unwrap().id, "t");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(client.get_task("t").await.unwrap().id, "t");
        assert!(!served.is_finished());
        f.engine.lifecycle().drain();
        f.engine.lifecycle().stopping();
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn a_call_open_at_the_age_finishes_before_the_connection_closes() {
        let f = fixture().await;
        let mut earlier = stored_task("earlier", None);
        earlier.request_id = Some("r".into());
        f.storage.create_task(&earlier, None, None).await.unwrap();
        let aging = Aging {
            age: Duration::from_millis(300),
            grace: Duration::from_secs(5),
        };
        let (_, addr, served) = serve_aged(&f.engine, aging).await;
        let mut h2 = H2::open(addr).await;
        let started = std::time::Instant::now();
        // Waits 1 s for a task that doesn't finish, then returns it.
        let request = ClassifyRequest {
            wait_seconds: 1,
            ..classify_data(&["m"], "r")
        };
        h2.call(1, "/apollo.v1.Inference/Classify", &request).await;

        let mut frames = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(frame) = h2.next().await {
                frames.push((started.elapsed(), frame));
            }
        });
        closed
            .await
            .expect("the connection closes once the call ends");
        // The GOAWAY comes first, at the age, and lets the call finish.
        let (at, goaway) = &frames[0];
        assert_eq!(goaway_code(goaway), 0);
        assert!(*at < Duration::from_millis(900), "{at:?}");
        let answer = frames
            .iter()
            .find(|(_, f)| f.kind == DATA && f.stream == 1)
            .expect("an answer");
        assert!(answer.0 >= Duration::from_secs(1), "{:?}", answer.0);
        let task = <apollo_proto::Task as prost::Message>::decode(&answer.1.payload[5..]).unwrap();
        assert_eq!(task.id, "earlier");
        let (_, last) = frames.iter().rfind(|(_, f)| f.stream == 1).unwrap();
        assert_eq!(
            (last.kind, last.flags & END_STREAM),
            (HEADERS, END_STREAM),
            "the call ends with its trailers"
        );

        f.engine.lifecycle().drain();
        f.engine.lifecycle().stopping();
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn a_call_still_open_after_the_grace_is_cut() {
        let f = fixture_with(NSFW).await;
        f.storage
            .create_task(&stored_task("t", None), None, None)
            .await
            .unwrap();
        let aging = Aging {
            age: Duration::from_millis(300),
            grace: Duration::from_millis(500),
        };
        let (url, _, served) = serve_aged(&f.engine, aging).await;
        let started = std::time::Instant::now();
        let upload = held_upload(apollo_client::Client::connect(url.clone()).await.unwrap());
        staged(&f.engine, 1).await;

        let cut = tokio::time::timeout(Duration::from_secs(2), upload)
            .await
            .expect("the upload is cut")
            .unwrap();
        assert!(cut.is_err(), "{cut:?}");
        // At the age (within 10%) plus the grace.
        assert!(
            started.elapsed() >= Duration::from_millis(750),
            "{:?}",
            started.elapsed()
        );
        // Its handler ended too, and removed what it staged.
        staged(&f.engine, 0).await;
        // The server goes on serving.
        assert!(!served.is_finished());
        let fresh = apollo_client::Client::connect(url).await.unwrap();
        assert_eq!(fresh.get_task("t").await.unwrap().id, "t");

        f.engine.lifecycle().drain();
        f.engine.lifecycle().stopping();
        ends_within(served, Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn with_connection_age_a_stop_still_closes_the_port_and_waits() {
        let f = fixture_with(NSFW).await;
        let aging = Aging {
            age: Duration::from_secs(60),
            grace: Duration::from_secs(300),
        };
        let (url, addr, served) = serve_aged(&f.engine, aging).await;
        let idle = H2::open(addr).await;
        let upload = held_upload(apollo_client::Client::connect(url).await.unwrap());
        staged(&f.engine, 1).await;

        let lc = f.engine.lifecycle();
        lc.drain();
        lc.stopping();
        let stopped = std::time::Instant::now();
        loop {
            match tokio::net::TcpStream::connect(addr).await {
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => break,
                outcome => {
                    assert!(
                        stopped.elapsed() < Duration::from_secs(1),
                        "still not refused: {outcome:?}"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        // Every open connection is told to finish at once.
        let mut idle = idle;
        let first = tokio::time::timeout(Duration::from_secs(1), idle.next())
            .await
            .expect("told to finish at the stop")
            .expect("before the connection ends");
        assert_eq!(goaway_code(&first), 0);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!served.is_finished(), "still waiting for the upload");

        lc.force();
        ends_within(served, Duration::from_secs(1)).await;
        let cut = tokio::time::timeout(Duration::from_secs(1), upload)
            .await
            .expect("the upload is cut")
            .unwrap();
        assert!(cut.is_err(), "{cut:?}");
    }
}
