//! `apollo-server` — the gRPC surface.
//!
//! - `service` — the `Inference` service (Classify, ClassifyStream, GetTask,
//!   WatchTask, ListTasks, CancelTask, ListModels), backed by an
//!   [`apollo_engine::Engine`], plus the `serve` helpers.
//! - `blocklist` — the `Blocklist` service (CreateList, AddHashes,
//!   RemoveHashes, RemoveByReference, AddTaskHashes, ListHashes, GetVersion,
//!   GetHash) on the PDQ blocklists in the database, for
//!   `[auth].blocklist_subjects` only.
//! - `convert` — proto <-> `apollo-domain` conversions (the engine is wire-free,
//!   so all protobuf knowledge lives here).
//! - `webhook` — [`GrpcWebhookSink`], the concrete outbound `TaskEvent` client
//!   injected into the engine.
//! - `auth` — PASETO v4 (asymmetric) token verification with per-token
//!   revocation, applied to the `Inference` and `Blocklist` services as a tonic
//!   interceptor (health/reflection stay open); identifies the [`Caller`] that
//!   owns tasks or may use the `Blocklist` service.
//! - `health` — [`Health`], the gRPC health names, following the engine's
//!   lifecycle.
//! - `staged_upload` — an uploaded file waiting for its task, removed when
//!   no task takes it over.
//! - `stop` — closing the port as the lifecycle stops, and
//!   [`serve_until_stopped`], which cuts what is left at the drain deadline.
//! - `age` — telling connections to reconnect at
//!   `[app].max_connection_age_secs`.
//!
//! Model validation is intentionally *not* duplicated here: `Engine::submit`
//! rejects unknown/disabled models and modality mismatches synchronously, and
//! [`service`] maps that error to gRPC `InvalidArgument`. Only the wire-level
//! checks (a set `media` and `run`, metadata and `wait_seconds` limits) live in
//! `convert`.

mod age;
mod auth;
mod blocklist;
mod convert;
mod health;
mod service;
mod staged_upload;
mod stop;
#[cfg(test)]
mod testing;
mod webhook;

pub use auth::{AuthError, AuthInterceptor, AuthSettings, Caller, Revocation, RevocationSource};
pub use blocklist::{BlocklistService, blocklist_service};
pub use health::Health;
pub use service::{
    InferenceService, ServeError, TlsSettings, inference_service, install_crypto_provider, serve,
    serve_on, serve_with_shutdown,
};
pub use stop::serve_until_stopped;
pub use webhook::GrpcWebhookSink;
