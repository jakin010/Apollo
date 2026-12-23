use apollo_proto::{ClassifyRequest, JudgeRequest, Part, Timestamp};

use super::StreamInit;
use crate::error::ClientError;

/// The most bytes of a submission's `request_id`. The server takes 128, which
/// leaves room for the `/<index>` of a media task.
const MAX_REQUEST_ID: usize = 120;

/// What [`Client::judge_subject`] judges: a Judge request, and the subject's
/// images and videos that are still to be classified.
///
/// ```
/// use apollo_client::{
///     ClassifyRequest, ClassifyRequestExt, JudgeRequest, JudgeRequestExt, MediaKind, StreamInit,
///     SubjectMedia, SubjectSubmission,
/// };
/// let submission = SubjectSubmission::new(
///     JudgeRequest::subject("profiles", "user-42")
///         .text_part("post-1", "post", "My newest painting")
///         .request_id("user-42-v1"),
///     [
///         SubjectMedia::request(
///             "photo-1",
///             "photo",
///             ClassifyRequest::image("https://example.com/boat.jpg", ["nsfw"]),
///         )
///         .parent("post-1"),
///         SubjectMedia::upload(
///             "photo-2",
///             "photo",
///             StreamInit::models(MediaKind::Image, ["nsfw"]),
///             b"the bytes of the image".to_vec(),
///         ),
///     ],
/// );
/// ```
///
/// [`Client::judge_subject`]: crate::Client::judge_subject
// No `Debug`, here and below: they hold the subject's texts, keys and media.
#[derive(Clone)]
#[non_exhaustive]
pub struct SubjectSubmission {
    /// Its `request_id` is required, and has at most 120 bytes.
    pub request: JudgeRequest,
    /// Become parts after those in `request.parts`, in this order.
    pub media: Vec<SubjectMedia>,
}

impl SubjectSubmission {
    pub fn new(request: JudgeRequest, media: impl IntoIterator<Item = SubjectMedia>) -> Self {
        Self {
            request,
            media: media.into_iter().collect(),
        }
    }

    pub(crate) fn check_request_id(&self) -> Result<(), ClientError> {
        match self.request.request_id.len() {
            0 => Err(ClientError::Config(
                "`request_id` of the Judge request is empty; `judge_subject` needs one".into(),
            )),
            1..=MAX_REQUEST_ID => Ok(()),
            _ => Err(ClientError::Config(format!(
                "`request_id` of the Judge request is over {MAX_REQUEST_ID} bytes"
            ))),
        }
    }
}

/// An image or a video of a [`SubjectSubmission`].
#[derive(Clone)]
#[non_exhaustive]
pub struct SubjectMedia {
    /// Your id for the part.
    pub id: String,
    /// A role the judge's policy declares.
    pub role: String,
    /// The id of the part this one belongs to.
    pub parent_id: Option<String>,
    /// When the image or video was made.
    pub created_at: Option<Timestamp>,
    pub source: MediaSource,
}

impl SubjectMedia {
    pub fn new(id: impl Into<String>, role: impl Into<String>, source: MediaSource) -> Self {
        Self {
            id: id.into(),
            role: role.into(),
            parent_id: None,
            created_at: None,
            source,
        }
    }

    /// Classified by `request`: a URL, or small inline data.
    pub fn request(
        id: impl Into<String>, role: impl Into<String>, request: ClassifyRequest,
    ) -> Self {
        Self::new(id, role, MediaSource::Request(request))
    }

    /// `data`, uploaded as a stream.
    pub fn upload(
        id: impl Into<String>, role: impl Into<String>, init: StreamInit, data: Vec<u8>,
    ) -> Self {
        Self::new(id, role, MediaSource::Upload(init, data))
    }

    /// It belongs to the part `parent_id`.
    #[must_use]
    pub fn parent(mut self, parent_id: impl Into<String>) -> Self {
        self.parent_id = Some(parent_id.into());
        self
    }

    /// It was made at `at`.
    #[must_use]
    pub fn created_at(mut self, at: Timestamp) -> Self {
        self.created_at = Some(at);
        self
    }

    /// What to classify, and the part it becomes, still without its content.
    pub(crate) fn into_source_and_part(self) -> (MediaSource, Part) {
        let part = Part {
            id: self.id,
            role: self.role,
            parent_id: self.parent_id.unwrap_or_default(),
            created_at: self.created_at,
            content: None,
        };
        (self.source, part)
    }
}

/// How the content of a [`SubjectMedia`] reaches the server.
/// [`Client::judge_subject`](crate::Client::judge_subject) replaces the
/// request id, class and `wait_seconds` set here.
#[derive(Clone)]
pub enum MediaSource {
    /// A URL, or small inline data.
    Request(ClassifyRequest),
    /// The bytes, streamed, so they may be larger than one request.
    Upload(StreamInit, Vec<u8>),
}
