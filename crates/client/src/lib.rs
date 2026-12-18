//! Client SDK for the **apollo** inference gRPC service.
//!
//! Two halves, matching the services the apollo server calls and serves:
//!
//! * [`Client`] — call the `Inference` service: [`Client::classify`],
//!   [`Client::classify_stream`], [`Client::get_task`], [`Client::watch_task`],
//!   [`Client::list_tasks`], [`Client::cancel_task`], [`Client::delete_task`],
//!   [`Client::list_models`];
//!   and, as a subject in the server's `[auth].blocklist_subjects`, the
//!   `Blocklist` service: [`Client::create_blocklist`],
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
//! [`ClassifyRequestExt`] constructors.
//!
//! Where things are:
//!
//! * `client`  — the client and its builder
//! * `dto`     — what an upload starts with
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
//!         println!("{}: {:?}", result.model, result.output);
//!     }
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
pub use dto::StreamInit;
pub use error::ClientError;
pub use ext::ClassifyRequestExt;
pub use webhook::{WebhookHandler, WebhookReceiver, serve_webhook, serve_webhook_with_shutdown};

// Re-export the wire types so downstreams don't need to depend on `apollo-proto`.
/// The `ModelResult.output` oneof (`Classification`, `Scan`, `Text`).
pub use apollo_proto::legacy::model_result::Output;
pub use apollo_proto::legacy::{
    ClassifyRequest, Label, ListModelsResponse, ListTasksRequest, ListTasksResponse, Media,
    ModelInfo, ModelOutputKind, ModelResult, ModelState, PipelineInfo, PipelineStepInfo, Progress,
    ResultView, StopIf, Task, Trigger,
};
pub use apollo_proto::{
    Ack, BlockedHash, BlocklistInfo, Classification, Error, ErrorType, ListHashesRequest,
    ListHashesResponse, ListMatch, ListVersions, MediaKind, PerceptualHash, Prediction, Sample,
    Scan, Segment, TaskEvent, TaskEventType, TaskState, TextOutput, TimedText, Timestamp,
    WriteHashesResponse,
};

/// The webhook signing scheme (header names, parsing them, the secret that signs
/// and verifies), for verifying
/// deliveries in a receiver you build yourself.
pub use apollo_proto::{EmptySecret, WebhookSecret, webhook_signature};

// `tonic::async_trait` is re-exported for implementing [`WebhookHandler`] without
// taking a direct dependency on the `async-trait` crate.
pub use tonic::async_trait;
