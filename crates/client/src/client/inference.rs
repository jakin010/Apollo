use apollo_proto::legacy::classify_chunk::Payload;
use apollo_proto::legacy::{
    CancelTaskRequest, ClassifyChunk, ClassifyRequest, DeleteTaskRequest, GetTaskRequest,
    ListModelsRequest, ListModelsResponse, ListTasksRequest, ListTasksResponse, ResultView, Task,
    WatchTaskRequest,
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
        let resp = self.inner.clone().classify(req).await?;
        Ok(resp.into_inner())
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
        let resp = self.inner.clone().classify_stream(req).await?;
        Ok(resp.into_inner())
    }

    /// Convenience over [`classify_stream`](Self::classify_stream) for content
    /// already fully in memory: streams a single buffer. Unless `init` sets
    /// them, the expected hash and size are those of `data`, so the server
    /// checks it received exactly that.
    pub async fn classify_stream_bytes(
        &self, mut init: StreamInit, data: Vec<u8>,
    ) -> Result<Task, ClientError> {
        if init.expected_blake3.is_none() && init.expected_size.is_none() {
            init.expect_content(&data);
        }
        self.classify_stream(init, futures::stream::once(async move { data }))
            .await
    }

    /// A task's state and per-model results (summary view: scans without
    /// their per-sample results).
    pub async fn get_task(&self, task_id: impl Into<String>) -> Result<Task, ClientError> {
        self.get_task_view(task_id, ResultView::Summary).await
    }

    /// [`get_task`](Self::get_task) with the given result detail.
    pub async fn get_task_view(
        &self, task_id: impl Into<String>, view: ResultView,
    ) -> Result<Task, ClientError> {
        let req = self.request(GetTaskRequest {
            task_id: task_id.into(),
            view: view as i32,
        })?;
        let resp = self.inner.clone().get_task(req).await?;
        Ok(resp.into_inner())
    }

    /// Follow a task: the task now, then again each time it changes; the
    /// stream ends once the task is completed, failed, cancelled or deleted.
    pub async fn watch_task(
        &self, task_id: impl Into<String>, view: ResultView,
    ) -> Result<futures::stream::BoxStream<'static, Result<Task, ClientError>>, ClientError> {
        use futures::StreamExt;
        let req = self.request(WatchTaskRequest {
            task_id: task_id.into(),
            view: view as i32,
        })?;
        let stream = self.inner.clone().watch_task(req).await?.into_inner();
        Ok(stream.map(|r| r.map_err(ClientError::from)).boxed())
    }

    /// Your tasks, newest first, a page at a time (pass the response's
    /// `next_page_token` as the next request's `page_token`).
    pub async fn list_tasks(
        &self, request: ListTasksRequest,
    ) -> Result<ListTasksResponse, ClientError> {
        let req = self.request(request)?;
        Ok(self.inner.clone().list_tasks(req).await?.into_inner())
    }

    /// Request cooperative cancellation of a task. Returns the task as it stands
    /// after the request: `CANCELLED`, unless it had already finished.
    pub async fn cancel_task(&self, task_id: impl Into<String>) -> Result<Task, ClientError> {
        let req = self.request(CancelTaskRequest {
            task_id: task_id.into(),
        })?;
        let resp = self.inner.clone().cancel_task(req).await?;
        Ok(resp.into_inner())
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
        let resp = self.inner.clone().delete_task(req).await?;
        Ok(resp.into_inner())
    }

    /// The server's models (with their labels) and pipelines.
    pub async fn list_models(&self) -> Result<ListModelsResponse, ClientError> {
        let req = self.request(ListModelsRequest {})?;
        Ok(self.inner.clone().list_models(req).await?.into_inner())
    }
}
