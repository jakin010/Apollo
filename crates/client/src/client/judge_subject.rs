use apollo_proto::part::Content;
use apollo_proto::{Part, Task, TaskState, TaskView, WorkClass, watch_event};
use futures::StreamExt;
use futures::stream::FuturesUnordered;

use super::client::Client;
use crate::dto::{MediaSource, SubjectMedia, SubjectSubmission};
use crate::error::ClientError;

/// The most media tasks of one call that are unfinished at once.
const MEDIA_AT_ONCE: usize = 8;

/// The longest a server lets a Classify wait for its task.
const MAX_WAIT_SECONDS: u32 = 300;

impl Client {
    /// Judge a subject with its media in one call: classify the media as bulk
    /// work, at most 8 at a time, wait for them, and submit the Judge with
    /// their task ids. Returns the judge's task, as [`judge`](Self::judge)
    /// does: finished only if the request's `wait_seconds` allowed for it.
    ///
    /// A media task that failed or was cancelled is passed on as well: the
    /// judge's policy decides what a missing result means.
    ///
    /// The request needs a `request_id` of at most 120 bytes. The media tasks
    /// get the ids `<request_id>/0`, `<request_id>/1` and so on, so calling
    /// again with the same submission repeats nothing and returns the same
    /// task.
    ///
    /// # Errors
    ///
    /// [`ClientError::Config`] for a `request_id` that is empty or too long,
    /// before anything is sent.
    ///
    /// [`ClientError::JudgeSubject`] for any error once the first media was
    /// started. It holds the ids of the media tasks made so far, because
    /// [`delete_subject`](Self::delete_subject) may not find them: no Judge
    /// task is known to refer to them. Call again with the same submission, or
    /// delete them with [`delete_task`](Self::delete_task). When the Judge call
    /// itself got no answer, its task may exist all the same: to delete
    /// everything, call `delete_subject` too. An upload whose answer was lost
    /// isn't in the list; the same call again finds its task. The error comes
    /// only once the server has answered every upload under way, which can take
    /// up to 300 seconds.
    ///
    /// ```no_run
    /// # async fn ex(client: apollo_client::Client, photo: Vec<u8>) -> Result<(), apollo_client::ClientError> {
    /// use apollo_client::{
    ///     JudgeRequest, JudgeRequestExt, MediaKind, StreamInit, SubjectMedia, SubjectSubmission,
    /// };
    ///
    /// let request = JudgeRequest::subject("profiles", "user-42")
    ///     .field("bio", "I paint boats.")
    ///     .request_id("user-42-v1")
    ///     .wait_seconds(60);
    /// let init = StreamInit::models(MediaKind::Image, ["nsfw"]);
    /// let media = [SubjectMedia::upload("photo-1", "photo", init, photo)];
    /// let task = client
    ///     .judge_subject(SubjectSubmission::new(request, media))
    ///     .await?;
    /// if let Some(judgement) = task.judgement {
    ///     println!("tier: {}", judgement.tier);
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn judge_subject(&self, submission: SubjectSubmission) -> Result<Task, ClientError> {
        submission.check_request_id()?;
        let SubjectSubmission { mut request, media } = submission;
        if media.is_empty() {
            return self.judge(request).await;
        }
        let (sources, parts): (Vec<MediaSource>, Vec<Part>) = media
            .into_iter()
            .map(SubjectMedia::into_source_and_part)
            .unzip();
        let media_tasks = self.classify_media(&request.request_id, sources).await?;
        request
            .parts
            .extend(parts.into_iter().zip(&media_tasks).map(|(part, id)| Part {
                content: Some(Content::TaskRef(id.clone())),
                ..part
            }));
        self.judge(request)
            .await
            .map_err(|error| ClientError::JudgeSubject {
                source: Box::new(error),
                media_tasks,
            })
    }

    /// Classifies `sources` and waits until each task has ended; their ids, in
    /// order. After the first error no further source is sent, and only the
    /// ids still missing are waited for.
    async fn classify_media(
        &self, request_id: &str, sources: Vec<MediaSource>,
    ) -> Result<Vec<String>, ClientError> {
        let mut ids: Vec<Option<String>> = vec![None; sources.len()];
        let mut unsent = sources.into_iter().enumerate();
        let mut sending = FuturesUnordered::new();
        let mut running = FuturesUnordered::new();
        let mut failure = None;
        loop {
            while failure.is_none()
                && sending.len() + running.len() < MEDIA_AT_ONCE
                && let Some((index, source)) = unsent.next()
            {
                let request_id = format!("{request_id}/{index}");
                sending.push(async move { (index, self.classify_bulk(source, request_id).await) });
            }
            futures::select! {
                (index, sent) = sending.select_next_some() => match sent {
                    Ok(task) => {
                        let ended = matches!(
                            task.state(),
                            TaskState::Completed
                                | TaskState::Failed
                                | TaskState::Cancelled
                                | TaskState::Deleted
                        );
                        if !ended && failure.is_none() {
                            running.push(self.ended(task.id.clone()));
                        }
                        ids[index] = Some(task.id);
                    }
                    Err(error) => {
                        failure.get_or_insert(error);
                        running.clear();
                    }
                },
                ended = running.select_next_some() => if let Err(error) = ended {
                    failure.get_or_insert(error);
                    running.clear();
                },
                complete => break,
            }
        }
        let media_tasks = ids.into_iter().flatten().collect();
        match failure {
            None => Ok(media_tasks),
            Some(error) => Err(ClientError::JudgeSubject {
                source: Box::new(error),
                media_tasks,
            }),
        }
    }

    /// Classifies `source` as bulk work under `request_id`; its task, finished
    /// if that took no longer than the server waits.
    async fn classify_bulk(
        &self, source: MediaSource, request_id: String,
    ) -> Result<Task, ClientError> {
        match source {
            MediaSource::Request(mut request) => {
                request.request_id = request_id;
                request.class = WorkClass::Bulk as i32;
                request.wait_seconds = MAX_WAIT_SECONDS;
                self.classify(request).await
            }
            MediaSource::Upload(mut init, data) => {
                init.request_id = Some(request_id);
                init.class = WorkClass::Bulk;
                init.wait_seconds = MAX_WAIT_SECONDS;
                self.classify_stream_bytes(init, data).await
            }
        }
    }

    /// Waits until the task `id` has ended. A watch that closes without the
    /// task means the task is gone, which the Judge call then reports.
    async fn ended(&self, id: String) -> Result<(), ClientError> {
        let mut events = self.watch_task(id, TaskView::Default).await?;
        while let Some(event) = events.next().await {
            if let Some(watch_event::Event::Task(_)) = event?.event {
                break;
            }
        }
        Ok(())
    }
}
