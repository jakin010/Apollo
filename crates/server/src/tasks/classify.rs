//! Taking a Classify or ClassifyStream in: the profile the caller may run,
//! the content staged as an upload, and the task the engine stored answered.

use std::time::Duration;

use futures::{Stream, TryStreamExt};
use tonic::Status;

use apollo_domain::MediaKind;
use apollo_domain::task::RunProfile;
use apollo_engine::EngineError;
use apollo_engine::submit::{ClassifySubmission, Content};
use apollo_engine::uploads::StagedUpload;
use apollo_proto as pb;
use apollo_proto::classify_chunk::Payload;

use super::{Idle, TasksService};
use crate::auth::Caller;
use crate::convert::{ClassifyRequest, ClassifyStreamInit, SourceContent, View, task_to_proto};
use crate::ext::{EngineErrorExt, StatusExt};

impl TasksService {
    /// A `Classify` from `caller` (none with authentication disabled),
    /// answered with its task.
    pub(super) async fn classify_request(
        &self, caller: Option<Caller>, req: pb::ClassifyRequest,
    ) -> Result<pb::Task, Status> {
        let req = ClassifyRequest::try_from(req).map_err(Status::invalid_argument)?;
        Self::may_run(caller.as_ref(), req.profile)?;
        let source = req.source;
        let content = match source.content {
            SourceContent::Input(input) => {
                if source.expected_blake3.is_some() || source.expected_size.is_some() {
                    return Err(Status::invalid_argument(
                        "`expected_blake3` and `expected_size` only apply to `data`",
                    ));
                }
                Content::Input(input)
            }
            SourceContent::Data { kind, bytes } => {
                if let Some(max) = self.engine.max_upload_bytes() {
                    Self::within_cap(source.expected_size, max)?;
                    if bytes.len() as u64 > max {
                        return Err(Status::too_large(format!(
                            "content exceeds the {max}-byte limit"
                        )));
                    }
                }
                let staged = self
                    .engine
                    .uploads()
                    .stage(kind, bytes)
                    .await
                    .map_err(EngineError::into_status)?;
                Content::Data(staged)
            }
        };
        let submission = ClassifySubmission {
            plan: req.plan,
            content,
            profile: req.profile,
            class: req.class,
            request_id: req.request_id,
            metadata: req.metadata,
            expected_blake3: source.expected_blake3,
            expected_size: source.expected_size,
        };
        self.submit(submission, caller, req.wait_seconds).await
    }

    /// A `ClassifyStream` from `caller`: its init frame, then its content
    /// staged as it arrives; answered with its task.
    pub(super) async fn classify_chunks(
        &self, caller: Option<Caller>,
        mut chunks: impl Stream<Item = Result<pb::ClassifyChunk, Status>> + Unpin,
    ) -> Result<pb::Task, Status> {
        let first = Idle::new(self.engine.upload_idle_timeout())
            .wait(chunks.try_next())
            .await?
            .ok_or_else(|| Status::invalid_argument("empty stream"))?;
        let Some(Payload::Init(init)) = first.payload else {
            return Err(Status::invalid_argument(
                "first message must be the init frame",
            ));
        };
        let init = ClassifyStreamInit::try_from(init).map_err(Status::invalid_argument)?;
        Self::may_run(caller.as_ref(), init.profile)?;
        // Content announced as larger than every instance takes is refused
        // before a byte of it is sent.
        if let Some(max) = self.engine.max_upload_bytes() {
            Self::within_cap(init.expected_size, max)?;
        }
        let staged = self
            .stage_stream(chunks, init.kind, init.expected_size)
            .await?;
        let submission = ClassifySubmission {
            plan: init.plan,
            content: Content::Stream(staged),
            profile: init.profile,
            class: init.class,
            request_id: init.request_id,
            metadata: init.metadata,
            expected_blake3: init.expected_blake3,
            expected_size: init.expected_size,
        };
        self.submit(submission, caller, init.wait_seconds).await
    }

    /// Stages `chunks`, the frames after the init frame, as an upload of
    /// `kind`. More than `expected_size` bytes, or more than the upload cap,
    /// end it at once; the BLAKE3 and the exact size are checked when the
    /// task is submitted. Dropped or refused, the upload is removed.
    pub(super) async fn stage_stream(
        &self, chunks: impl Stream<Item = Result<pb::ClassifyChunk, Status>>, kind: MediaKind,
        expected_size: Option<u64>,
    ) -> Result<StagedUpload, Status> {
        let mut chunks = std::pin::pin!(chunks);
        let mut upload = self
            .engine
            .uploads()
            .create(kind)
            .await
            .map_err(EngineError::into_status)?;
        let cap = self.engine.max_upload_bytes();
        let mut idle = Idle::new(self.engine.upload_idle_timeout());
        while let Some(chunk) = idle.wait(chunks.try_next()).await? {
            match chunk.payload {
                Some(Payload::Data(bytes)) => {
                    let total = upload.size() + bytes.len() as u64;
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
                    if bytes.is_empty() {
                        continue;
                    }
                    upload
                        .write(bytes)
                        .await
                        .map_err(EngineError::into_status)?;
                    // Counted from here: the write is the server's time.
                    idle.reset();
                }
                Some(Payload::Init(_)) => {
                    return Err(Status::invalid_argument("unexpected second init frame"));
                }
                None => {}
            }
        }
        upload.finish().map_err(EngineError::into_status)
    }

    /// An `expected_size` above the upload cap `max` is refused: every
    /// instance would refuse the content.
    fn within_cap(expected_size: Option<u64>, max: u64) -> Result<(), Status> {
        match expected_size {
            Some(size) if size > max => Err(Status::too_large(format!(
                "expected_size {size} exceeds the {max}-byte upload limit"
            ))),
            _ => Ok(()),
        }
    }

    /// The calibration profile needs the `calibrator` scope. With
    /// authentication disabled there is no caller, and every profile runs.
    fn may_run(caller: Option<&Caller>, profile: RunProfile) -> Result<(), Status> {
        match caller {
            Some(caller) if !caller.may_run(profile) => Err(Status::permission_denied(
                "only the subjects in the `calibrator` scope of [auth.scopes] may run the calibration profile",
            )),
            _ => Ok(()),
        }
    }

    /// Submits `submission` as `caller`'s, and answers with its task.
    async fn submit(
        &self, submission: ClassifySubmission, caller: Option<Caller>, wait_seconds: u32,
    ) -> Result<pb::Task, Status> {
        let owner = caller.map(|c| c.subject);
        let submitted = self
            .engine
            .classify(submission, owner)
            .await
            .map_err(EngineError::into_status)?;
        self.answer(&submitted.id, wait_seconds).await
    }

    /// The submitted task `id`: once finished or after `wait_seconds`, or as it
    /// is now.
    pub(super) async fn answer(&self, id: &str, wait_seconds: u32) -> Result<pb::Task, Status> {
        if wait_seconds > 0 {
            let wait = Duration::from_secs(wait_seconds.into());
            self.engine
                .wait_for(id, wait)
                .await
                .map_err(EngineError::into_status)?;
        }
        let read = self
            .engine
            .get(id, View::Default.into())
            .await
            .map_err(EngineError::into_status)?
            .ok_or_else(|| Status::failed(format!("task `{id}` disappeared")))?;
        Ok(task_to_proto(read.task, View::Default, 0))
    }
}
