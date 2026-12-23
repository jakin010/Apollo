//! Client SDK for the **apollo** inference gRPC service.
//!
//! Two halves, matching the services the apollo server calls and serves:
//!
//! * [`Client`] — call the `Tasks` service: [`Client::classify`],
//!   [`Client::classify_stream`], [`Client::classify_stream_bytes`],
//!   [`Client::get_task`], [`Client::get_task_view`], [`Client::watch_task`],
//!   [`Client::list_tasks`], [`Client::cancel_task`], [`Client::delete_task`],
//!   [`Client::judge`], [`Client::judge_subject`], [`Client::delete_subject`];
//!   the `Catalog` service: [`Client::catalog`];
//!   and, as a subject in the `blocklist` scope of the server's
//!   `[auth.scopes]`, the `Blocklist` service: [`Client::create_blocklist`],
//!   [`Client::add_blocked_hashes`], [`Client::remove_blocked_hashes`],
//!   [`Client::remove_blocked_reference`], [`Client::add_task_hashes`],
//!   [`Client::list_blocked_hashes`], [`Client::blocklist_version`],
//!   [`Client::get_blocked_hash`].
//!   `https://` endpoints use TLS.
//! * [`serve_webhook`] + [`WebhookHandler`] — stand up the `Webhook` receiver so
//!   apollo can push task events to you. Point the apollo server's
//!   `[webhook].url` at the address you serve on. Enable the `reflection` feature
//!   to expose gRPC server reflection on the receiver.
//!
//! All protobuf message types are re-exported here, so depending on this crate is
//! enough — you do not need `apollo-proto` directly. Build requests with the
//! [`ClassifyRequestExt`] constructors and with [`JudgeRequestExt`].
//!
//! Where things are:
//!
//! * `client`  — the client and its builder
//! * `dto`     — what an upload starts with, and a subject with its media
//! * `ext`     — request constructors and connection setup
//! * `webhook` — the receiver
//!
//! ```no_run
//! # async fn ex() -> Result<(), Box<dyn std::error::Error>> {
//! use apollo_client::{ClassifyRequest, ClassifyRequestExt, Client, TaskState};
//!
//! // The server requires a token by default (mint one with `apollo token`).
//! let client = Client::builder("http://127.0.0.1:8080")
//!     .token("v4.public.…")
//!     .build()
//!     .await?;
//! let task = client
//!     .classify(ClassifyRequest::image("https://example.com/cat.jpg", ["resnet"]).wait_seconds(30))
//!     .await?;
//! if task.state() == TaskState::Completed {
//!     for result in &task.results {
//!         println!("{}: {:?} fired on {:?}", result.step, result.value, result.triggered);
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! Judge a subject with its media in one call. When it fails after the first
//! media was started, the error names the media tasks: send the same
//! submission again, or delete them.
//!
//! ```no_run
//! # async fn ex(client: apollo_client::Client, photo: Vec<u8>) -> Result<(), apollo_client::ClientError> {
//! use apollo_client::{
//!     ClientError, JudgeRequest, JudgeRequestExt, MediaKind, StreamInit, SubjectMedia,
//!     SubjectSubmission,
//! };
//!
//! let request = JudgeRequest::subject("profiles", "user-42")
//!     .field("bio", "I paint boats.")
//!     .text_part("post-1", "post", "New boat, new paint.")
//!     .request_id("user-42-v1")
//!     .wait_seconds(60);
//! let init = StreamInit::models(MediaKind::Image, ["nsfw"]);
//! let media = [SubjectMedia::upload("photo-1", "photo", init, photo)];
//! let submission = SubjectSubmission::new(request, media);
//!
//! let mut judged = client.judge_subject(submission.clone()).await;
//! if matches!(judged, Err(ClientError::JudgeSubject { .. })) {
//!     // Repeats nothing that was done already.
//!     judged = client.judge_subject(submission).await;
//! }
//! match judged {
//!     Ok(task) => {
//!         if let Some(judgement) = task.judgement {
//!             println!("tier: {}", judgement.tier);
//!         }
//!     }
//!     Err(ClientError::JudgeSubject { source, media_tasks }) => {
//!         // No Judge task is known to refer to them, so `delete_subject` may not
//!         // find them.
//!         for id in media_tasks {
//!             client.delete_task(id).await?;
//!         }
//!         return Err(*source);
//!     }
//!     Err(error) => return Err(error),
//! }
//! # Ok(()) }
//! ```
//!
//! ```no_run
//! # async fn ex() -> Result<(), Box<dyn std::error::Error>> {
//! use apollo_client::{serve_webhook, WebhookHandler, TaskEvent, Ack};
//! use tonic::{Response, Status};
//!
//! struct Sink;
//! #[tonic::async_trait]
//! impl WebhookHandler for Sink {
//!     async fn on_event(&self, event: TaskEvent) -> Result<Response<Ack>, Status> {
//!         let kind = event.r#type();
//!         let task = event.task.unwrap_or_default();
//!         println!("{kind:?}: task {} is {:?}", task.id, task.state());
//!         Ok(Response::new(Ack {}))
//!     }
//! }
//! serve_webhook("0.0.0.0:9090".parse()?, Sink).await?;
//! # Ok(()) }
//! ```

mod client;
mod dto;
mod error;
mod ext;
mod webhook;

pub use client::{Client, ClientBuilder};
pub use dto::{MediaSource, StreamInit, SubjectMedia, SubjectSubmission};
pub use error::ClientError;
pub use ext::{ClassifyRequestExt, JudgeRequestExt};
pub use webhook::{WebhookHandler, WebhookReceiver, serve_webhook, serve_webhook_with_shutdown};

// Re-export the wire types so downstreams don't need to depend on `apollo-proto`.
pub use apollo_proto::{
    AbstainReason, Ack, AddTaskHashesRequest, AttributeType, AttributeValue, BlockedHash,
    BlocklistInfo, CatalogAttribute, CatalogJudge, CatalogModel, CatalogReply, CatalogSet,
    Classification, ClassifyRequest, Coverage, DecidingEvidence, DeleteSubjectReply,
    DeleteSubjectRequest, Error, ErrorType, JudgeRequest, JudgeState, JudgedLabel, JudgedSet,
    Judgement, Label, ListHashesRequest, ListHashesResponse, ListMatch, ListTasksReply,
    ListTasksRequest, ListVersions, MediaKind, ModelList, Part, PerceptualHash, Prediction,
    Progress, ReadState, ReviewEntry, ReviewLabel, RunProfile, Sample, Scan, Segment, SetAbout,
    SetKind, Source, StepResult, StepState, SubjectField, Task, TaskEvent, TaskEventType, TaskKind,
    TaskState, TaskView, TextOutput, TimedText, Timestamp, Unit, UnitRef, Unread, Value,
    WatchEvent, WorkClass, WriteHashesResponse,
};
// The oneofs of the wire messages: a request's `Plan`, a source's `Content`,
// a part's `Content`, an attribute's `Value`, the `Kind` of a unit and of a
// unit reference, a value's `Output`, a watch event's `Event`.
pub use apollo_proto::{
    attribute_value, classify_request, part, source, unit, unit_ref, value, watch_event,
};

/// The webhook signing scheme (header names, parsing them, the secret that signs
/// and verifies), for verifying
/// deliveries in a receiver you build yourself.
pub use apollo_proto::{EmptySecret, WebhookSecret, webhook_signature};

// `tonic::async_trait` is re-exported for implementing [`WebhookHandler`] without
// taking a direct dependency on the `async-trait` crate.
pub use tonic::async_trait;
