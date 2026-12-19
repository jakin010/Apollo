//! `apollo-server` — the gRPC surface.
//!
//! - `inference` — the legacy `Inference` service (Classify, ClassifyStream,
//!   GetTask, WatchTask, ListTasks, CancelTask, ListModels) on the legacy
//!   [`apollo_engine::Engine`]; no longer served, kept until it is deleted.
//! - `tasks` — the `Tasks` service (Classify, ClassifyStream, Get, Watch, List,
//!   Cancel, Delete) on the new engine handle
//!   ([`apollo_engine::lifecycle::Engine`]); its uploads are staged by the
//!   engine and removed when no task takes them.
//! - `catalog` — the `Catalog` service (Get): the configured models, as the
//!   new engine handle lists them; any caller may read it.
//! - `blocklist` — the `Blocklist` service (CreateList, AddHashes,
//!   RemoveHashes, RemoveByReference, AddTaskHashes, ListHashes, GetVersion,
//!   GetHash) on the PDQ blocklists in the database, for the
//!   `[auth.scopes]` `blocklist` scope only.
//! - `convert` — proto <-> `apollo-domain` conversions (the engine is wire-free,
//!   so all protobuf knowledge lives here).
//! - `ext` — engine errors and size limits as gRPC statuses, who calls, and
//!   which tasks they may see.
//! - `webhook` — [`GrpcWebhookSink`], the concrete outbound `TaskEvent` client
//!   injected into the engine handle.
//! - `auth` — PASETO v4 (asymmetric) token verification with per-token
//!   revocation, applied to the `Tasks`, `Catalog` and `Blocklist` services as
//!   a tonic interceptor (health/reflection stay open); identifies the
//!   [`Caller`] that owns tasks or may use the `Blocklist` service.
//! - `serve` — serving `Tasks`, `Catalog` and `Blocklist` on the engine
//!   handle on a port, optionally over TLS; [`Health`], the gRPC health
//!   names, following the engine's lifecycle; closing the port as the
//!   lifecycle stops, with [`serve_until_stopped`] cutting what is left at
//!   the drain deadline; and telling connections to reconnect at
//!   `[app].max_connection_age_secs`.
//!
//! Model validation is intentionally *not* duplicated here: the engine's
//! submit rejects unknown/disabled models and modality mismatches
//! synchronously, and `ext` maps that error to gRPC `InvalidArgument`. Only the wire-level
//! checks (a set `media` and `run`, metadata and `wait_seconds` limits) live in
//! `convert`.

mod auth;
mod blocklist;
mod catalog;
mod convert;
mod ext;
mod inference;
mod serve;
mod tasks;
#[cfg(test)]
mod testing;
mod webhook;

pub use auth::{
    AuthError, AuthInterceptor, AuthSettings, Caller, RevocationSource, ScopeSubjects, Scopes,
};
pub use blocklist::{BlocklistService, blocklist_service};
pub use catalog::{CatalogService, catalog_service};
pub use inference::{InferenceService, inference_service};
pub use serve::{
    Health, ServeError, TlsSettings, install_crypto_provider, serve, serve_on, serve_until_stopped,
    serve_with_shutdown,
};
pub use tasks::{TasksService, tasks_service};
pub use webhook::GrpcWebhookSink;
