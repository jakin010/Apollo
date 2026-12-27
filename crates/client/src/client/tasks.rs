use apollo_proto::classify_chunk::Payload;
use apollo_proto::{
    CancelTaskRequest, ClassifyChunk, ClassifyRequest, DeleteSubjectReply, DeleteSubjectRequest,
    DeleteTaskRequest, GetTaskRequest, JudgeRequest, ListTasksReply, ListTasksRequest, Task,
    TaskView, WatchEvent, WatchTaskRequest,
};

use super::client::Client;
use crate::dto::StreamInit;
use crate::error::ClientError;

/// Bytes per `ClassifyStream` data frame. Well under the default 4 MiB gRPC
/// message ceiling.
const STREAM_CHUNK: usize = 64 * 1024;

impl Client {
    /// Submit a single input. Returns the task: queued, or finished if the
    /// request's `wait_seconds` allowed for it. Build `request` with the
    /// [`ClassifyRequestExt`](crate::ClassifyRequestExt) constructors.
    pub async fn classify(&self, request: ClassifyRequest) -> Result<Task, ClientError> {
        let req = self.request(request)?;
        Ok(self.tasks.clone().classify(req).await?.into_inner())
    }

    /// Submit one subject, such as a profile with its posts, to a configured
    /// judge. Returns the task, as [`classify`](Self::classify) does; once
    /// finished it holds the `judgement`. Images and videos are given as the
    /// ids of their finished Classify tasks. Build `request` with
    /// [`JudgeRequestExt`](crate::JudgeRequestExt).
    ///
    /// ```no_run
    /// # async fn ex(client: apollo_client::Client) -> Result<(), apollo_client::ClientError> {
    /// use apollo_client::{ClassifyRequest, ClassifyRequestExt, JudgeRequest, JudgeRequestExt, WorkClass};
    ///
    /// let photo = client
    ///     .classify(
    ///         ClassifyRequest::image("https://example.com/boat.jpg", ["nsfw"])
    ///             .with_class(WorkClass::Bulk)
    ///             .wait_seconds(60),
    ///     )
    ///     .await?;
    /// let task = client
    ///     .judge(
    ///         JudgeRequest::subject("profiles", "user-42")
    ///             .field("bio", "I paint boats.")
    ///             .source("photo-1", "photo", photo.id)
    ///             .wait_seconds(60),
    ///     )
    ///     .await?;
    /// if let Some(judgement) = task.judgement {
    ///     println!("tier: {}", judgement.tier);
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn judge(&self, request: JudgeRequest) -> Result<Task, ClientError> {
        let req = self.request(request)?;
        Ok(self.tasks.clone().judge(req).await?.into_inner())
    }

    /// Stream the raw bytes of a single input and create a task for it, feeding a
    /// stream of byte chunks — keep yielding buffers until the stream ends, then
    /// the task is submitted. Use this to stream a large file (or a live source)
    /// without buffering it all in memory: wrap a reader with
    /// `tokio_util::io::ReaderStream`, drive a channel with
    /// `tokio_stream::wrappers::ReceiverStream`, or pass `futures::stream::iter`.
    /// Each yielded buffer is fragmented into ≤64 KiB content frames. Returns the
    /// task, as [`classify`](Self::classify) does.
    ///
    /// The init goes out before the content, so the server can check the
    /// upload only against a hash and size `init` already holds: set them with
    /// [`StreamInit::expect_content`] or [`StreamInit::expect_blake3`], or use
    /// [`classify_stream_bytes`](Self::classify_stream_bytes), which sets them
    /// itself.
    ///
    /// The server stages the bytes to disk as they arrive and enforces the upload
    /// cap incrementally, so nothing has to be held in memory end to end.
    pub async fn classify_stream(
        &self, init: StreamInit, chunks: impl futures::Stream<Item = Vec<u8>> + Send + 'static,
    ) -> Result<Task, ClientError> {
        use futures::StreamExt;
        let init_frame = ClassifyChunk {
            payload: Some(Payload::Init(init.into())),
        };
        // The init frame first, then every buffer fragmented into wire-sized
        // content frames, in order.
        let data_frames = chunks.flat_map(|buf| {
            let frames: Vec<ClassifyChunk> = buf
                .chunks(STREAM_CHUNK)
                .map(|c| ClassifyChunk {
                    payload: Some(Payload::Data(c.to_vec())),
                })
                .collect();
            futures::stream::iter(frames)
        });
        let stream = futures::stream::once(async move { init_frame }).chain(data_frames);
        let req = self.request(stream)?;
        Ok(self.tasks.clone().classify_stream(req).await?.into_inner())
    }

    /// Convenience over [`classify_stream`](Self::classify_stream) for content
    /// already fully in memory: streams a single buffer. Unless `init` sets
    /// them, the expected BLAKE3 and size are those of `data`, each on its
    /// own, so the server checks it received exactly that. An
    /// `expected_size` other than the size of `data` is refused before
    /// anything is sent.
    pub async fn classify_stream_bytes(
        &self, mut init: StreamInit, data: Vec<u8>,
    ) -> Result<Task, ClientError> {
        let size = data.len() as u64;
        match init.expected_size {
            Some(expected) if expected != size => {
                return Err(ClientError::ExpectedSize {
                    expected,
                    actual: size,
                });
            }
            _ => init.expected_size = Some(size),
        }
        if init.expected_blake3.is_none() {
            init.expected_blake3 = Some(*blake3::hash(&data).as_bytes());
        }
        self.classify_stream(init, futures::stream::once(async move { data }))
            .await
    }

    /// A task's state and results in the `DEFAULT` view: every result, a
    /// scan's per-sample results left out.
    pub async fn get_task(&self, task_id: impl Into<String>) -> Result<Task, ClientError> {
        self.get_task_view(task_id, TaskView::Default).await
    }

    /// [`get_task`](Self::get_task) in the given view: `FULL` adds every
    /// classified sample, `CURRENT_THRESHOLDS` works `triggered` and
    /// `segments` out again against the thresholds in force now.
    pub async fn get_task_view(
        &self, task_id: impl Into<String>, view: TaskView,
    ) -> Result<Task, ClientError> {
        let req = self.request(GetTaskRequest {
            task_id: task_id.into(),
            view: view as i32,
        })?;
        Ok(self.tasks.clone().get(req).await?.into_inner())
    }

    /// Follow a task: its progress each time it changes, then the task itself
    /// in `view` once it is completed, failed, cancelled or deleted, which
    /// ends the stream.
    pub async fn watch_task(
        &self, task_id: impl Into<String>, view: TaskView,
    ) -> Result<futures::stream::BoxStream<'static, Result<WatchEvent, ClientError>>, ClientError>
    {
        use futures::StreamExt;
        let req = self.request(WatchTaskRequest {
            task_id: task_id.into(),
            view: view as i32,
        })?;
        let stream = self.tasks.clone().watch(req).await?.into_inner();
        Ok(stream.map(|r| r.map_err(ClientError::from)).boxed())
    }

    /// Your tasks, newest first, a page at a time (pass the reply's
    /// `next_page_token` as the next request's `page_token`).
    pub async fn list_tasks(
        &self, request: ListTasksRequest,
    ) -> Result<ListTasksReply, ClientError> {
        let req = self.request(request)?;
        Ok(self.tasks.clone().list(req).await?.into_inner())
    }

    /// Cancel a task. Returns it as it stands after the request: a waiting task
    /// is `CANCELLED`. A running one may still be `PROCESSING`: it ends
    /// `CANCELLED`, or `COMPLETED` or `FAILED` when its run ends before it
    /// learns of the cancel. One that had finished is unchanged.
    pub async fn cancel_task(&self, task_id: impl Into<String>) -> Result<Task, ClientError> {
        let req = self.request(CancelTaskRequest {
            task_id: task_id.into(),
        })?;
        Ok(self.tasks.clone().cancel(req).await?.into_inner())
    }

    /// Delete a task's data now rather than at retention: its results,
    /// samples, upload and the result-cache entries made from its content
    /// (stopping it first if it still runs). Returns the tombstone left in
    /// its place (`DELETED`, no results), which keeps its `request_id`: a
    /// resubmission with that key is refused with `FAILED_PRECONDITION` until
    /// retention removes the tombstone. Deleting it again returns it again.
    pub async fn delete_task(&self, task_id: impl Into<String>) -> Result<Task, ClientError> {
        let req = self.request(DeleteTaskRequest {
            task_id: task_id.into(),
        })?;
        Ok(self.tasks.clone().delete(req).await?.into_inner())
    }

    /// Delete your Judge tasks about one subject, and the Classify tasks their
    /// parts refer to unless `keep_sources` is set. An empty `judge` means
    /// every judge. A key nothing was judged under deletes nothing and is no
    /// error.
    ///
    /// Call again while the reply's `more` is true, or when the call got no
    /// answer (`UNAVAILABLE`, a timeout); a repeat is safe. The client doesn't
    /// repeat by itself.
    ///
    /// Some sources can't be found by the key: those an earlier call kept,
    /// those whose Judge request was refused or never sent, and those of a
    /// Judge task that was deleted on its own or has expired. Delete them with
    /// [`delete_task`](Self::delete_task).
    pub async fn delete_subject(
        &self, request: DeleteSubjectRequest,
    ) -> Result<DeleteSubjectReply, ClientError> {
        let req = self.request(request)?;
        Ok(self.tasks.clone().delete_subject(req).await?.into_inner())
    }
}
